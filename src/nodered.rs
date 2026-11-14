//! Node-RED 리버스 프록시
//!
//! Node-RED는 127.0.0.1:1880에만 바인딩되어 있어 밖에서 직접 접근할 수 없다.
//! HOS가 자신의 HTTPS(5443) 위에서 /nodered/ 경로로 대신 중계한다.
//!
//! 이렇게 감싸는 이유:
//!  1. HOS는 HTTPS인데 Node-RED는 HTTP라서, iframe에 그냥 넣으면 브라우저가
//!     mixed content로 막아버린다. 같은 오리진으로 감싸면 이 문제가 사라진다.
//!  2. 나중에 HOS에 로그인이 붙으면 Node-RED도 자동으로 그 뒤에서 보호된다.
//!
//! Node-RED의 httpAdminRoot가 이미 "/nodered/"라서 경로를 1:1 그대로 넘긴다.
//! (경로를 갈아끼우지 않으므로 에디터가 만들어내는 절대 URL이 그대로 들어맞는다)
//!
//! 에디터는 /nodered/comms 웹소켓으로 노드 상태·디버그 메시지·배포 알림을 받는다.
//! 이걸 중계하지 않으면 에디터가 "연결 끊김" 상태로 반쪽만 동작하므로 WS도 함께 중계한다.

use axum::body::{Body, Bytes};
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{Message as AxumMsg, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, HeaderName, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message as TungMsg;

/// Node-RED가 듣고 있는 로컬 주소. settings.js에서 uiHost를 127.0.0.1로 고정해 두었다.
const NODERED_ADDR: &str = "127.0.0.1:1880";

/// 홉바이홉 헤더 — 중계할 때 그대로 넘기면 안 되는 것들.
/// host는 업스트림 주소로 새로 세팅해야 하므로 함께 걸러낸다.
fn is_hop_by_hop(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "host"
            | "content-length"
    )
}

/// /nodered, /nodered-api 이하 모든 요청의 진입점.
/// 웹소켓 업그레이드 요청이면 WS 중계로, 아니면 평범한 HTTP 중계로 보낸다.
pub async fn proxy(
    // axum 0.8에는 Option<WebSocketUpgrade> 추출자가 없다. Result로 받아
    // "업그레이드 요청이었나"를 판별한다(Err면 평범한 HTTP 요청).
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path_and_query = uri
        .path_and_query()
        .map(|pq| pq.as_str().to_owned())
        .unwrap_or_else(|| uri.path().to_owned());

    match ws {
        Ok(upgrade) => {
            let upstream = format!("ws://{NODERED_ADDR}{path_and_query}");
            upgrade.on_upgrade(move |socket| pump_websocket(socket, upstream))
        }
        Err(_) => forward_http(method, path_and_query, headers, body).await,
    }
}

/// 평범한 HTTP 요청을 Node-RED로 넘기고 응답을 되돌려준다.
async fn forward_http(method: Method, path_and_query: String, headers: HeaderMap, body: Bytes) -> Response {
    let url = format!("http://{NODERED_ADDR}{path_and_query}");

    let client = reqwest::Client::new();
    let mut req = client.request(method, &url);
    for (name, value) in headers.iter() {
        if !is_hop_by_hop(name) {
            req = req.header(name, value);
        }
    }
    if !body.is_empty() {
        req = req.body(body.to_vec());
    }

    let upstream = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("[Node-RED 중계] 요청 실패 {url}: {e}");
            return (
                StatusCode::BAD_GATEWAY,
                "Node-RED에 연결할 수 없습니다. 서비스가 실행 중인지 확인하세요.",
            )
                .into_response();
        }
    };

    let status = upstream.status();
    let upstream_headers = upstream.headers().clone();
    let bytes = match upstream.bytes().await {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!("[Node-RED 중계] 응답 본문 읽기 실패: {e}");
            return (StatusCode::BAD_GATEWAY, "Node-RED 응답을 읽지 못했습니다.").into_response();
        }
    };

    let mut response = Response::builder().status(status);
    for (name, value) in upstream_headers.iter() {
        if !is_hop_by_hop(name) {
            response = response.header(name, value);
        }
    }
    response
        .body(Body::from(bytes))
        .unwrap_or_else(|_| (StatusCode::INTERNAL_SERVER_ERROR, "응답 생성 실패").into_response())
}

/// 브라우저 <-> HOS <-> Node-RED 사이의 웹소켓을 양방향으로 그대로 흘려보낸다.
async fn pump_websocket(client: WebSocket, upstream_url: String) {
    let (upstream, _) = match tokio_tungstenite::connect_async(&upstream_url).await {
        Ok(pair) => pair,
        Err(e) => {
            tracing::warn!("[Node-RED 중계] 웹소켓 연결 실패 {upstream_url}: {e}");
            return;
        }
    };

    let (mut client_tx, mut client_rx) = client.split();
    let (mut up_tx, mut up_rx) = upstream.split();

    // 브라우저 -> Node-RED
    let to_upstream = async {
        while let Some(Ok(msg)) = client_rx.next().await {
            let converted = match msg {
                AxumMsg::Text(t) => TungMsg::text(t.as_str().to_owned()),
                AxumMsg::Binary(b) => TungMsg::binary(b.to_vec()),
                AxumMsg::Ping(b) => TungMsg::Ping(b.to_vec().into()),
                AxumMsg::Pong(b) => TungMsg::Pong(b.to_vec().into()),
                AxumMsg::Close(_) => break,
            };
            if up_tx.send(converted).await.is_err() {
                break;
            }
        }
        let _ = up_tx.close().await;
    };

    // Node-RED -> 브라우저
    let to_client = async {
        while let Some(Ok(msg)) = up_rx.next().await {
            let converted = match msg {
                TungMsg::Text(t) => AxumMsg::Text(t.as_str().to_owned().into()),
                TungMsg::Binary(b) => AxumMsg::Binary(b.to_vec().into()),
                TungMsg::Ping(b) => AxumMsg::Ping(b.to_vec().into()),
                TungMsg::Pong(b) => AxumMsg::Pong(b.to_vec().into()),
                TungMsg::Close(_) => break,
                // raw frame은 중계 대상이 아니다
                TungMsg::Frame(_) => continue,
            };
            if client_tx.send(converted).await.is_err() {
                break;
            }
        }
        let _ = client_tx.close().await;
    };

    // 어느 한쪽이 끊기면 같이 정리한다.
    tokio::select! {
        _ = to_upstream => {}
        _ = to_client => {}
    }
}
