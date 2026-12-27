use comfyui_rs::{ComfyClient, GenerationOutcome};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn request_line(socket: &mut TcpStream) -> String {
    let mut data = Vec::new();
    let mut byte = [0u8; 1];
    while !data.ends_with(b"\r\n\r\n") && data.len() < 8192 {
        assert_eq!(socket.read(&mut byte).await.unwrap(), 1);
        data.push(byte[0]);
    }
    String::from_utf8(data)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .to_string()
}

async fn send_response(socket: &mut TcpStream, status: &str, body: &str) {
    let message = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    socket.write_all(message.as_bytes()).await.unwrap();
    socket.shutdown().await.unwrap();
}

async fn ordinary_completion(websocket: bool, fail: bool) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let client = ComfyClient::new(format!("http://{}", listener.local_addr().unwrap()))
        .with_http_client(reqwest::Client::builder().no_proxy().build().unwrap());
    let server = tokio::spawn(async move {
        if websocket {
            let (mut socket, _) = listener.accept().await.unwrap();
            assert!(request_line(&mut socket).await.starts_with("GET /ws?"));
            send_response(&mut socket, "400 Bad Request", "{}").await;
        }
        let (mut socket, _) = listener.accept().await.unwrap();
        assert!(request_line(&mut socket)
            .await
            .starts_with("GET /history/prompt "));
        let body = if fail {
            r#"{"prompt":{"status":{"status_str":"error","completed":false}}}"#
        } else {
            r#"{"prompt":{"status":{"status_str":"success","completed":true},"outputs":{"7":{"images":[{"filename":"marker.png","subfolder":"","type":"output"}]}}}}"#
        };
        send_response(&mut socket, "200 OK", body).await;
    });
    let outcome = tokio::time::timeout(Duration::from_secs(4), async {
        let outcome = if websocket {
            client
                .wait_for_completion_ws("prompt", Duration::from_secs(2), |_| {})
                .await
        } else {
            client
                .wait_for_completion("prompt", Duration::from_secs(2))
                .await
        }
        .unwrap();
        server.await.unwrap();
        outcome
    })
    .await
    .unwrap();
    if fail {
        assert!(matches!(outcome, GenerationOutcome::Failed { .. }));
    } else {
        match outcome {
            GenerationOutcome::Completed { images } => {
                assert_eq!(images.len(), 1);
                assert_eq!(images[0].filename, "marker.png");
            }
            other => panic!("expected completed: {other:?}"),
        }
    }
}

#[tokio::test]
async fn ordinary_poll_completion() {
    ordinary_completion(false, false).await;
}
#[tokio::test]
async fn ordinary_poll_error() {
    ordinary_completion(false, true).await;
}
#[tokio::test]
async fn ordinary_ws_fallback_completion() {
    ordinary_completion(true, false).await;
}
