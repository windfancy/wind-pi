//! Gist sharing against a local HTTP server.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use wind_pi::share::share_gist_at;

async fn serve(status: &str, body: &str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let status = status.to_string();
    let body = body.to_string();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            let read = socket.read(&mut buffer).await.unwrap();
            if read == 0 {
                break;
            }
            request.extend_from_slice(&buffer[..read]);
            if let Some(position) = request.windows(4).position(|window| window == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&request[..position]);
                let length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        if name.eq_ignore_ascii_case("content-length") {
                            value.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                if request.len() >= position + 4 + length {
                    break;
                }
            }
        }
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(response.as_bytes()).await.unwrap();
    });
    format!("http://127.0.0.1:{port}")
}

#[tokio::test]
async fn uploads_a_secret_gist() {
    let api = serve(
        "201 Created",
        r#"{"html_url":"https://gist.github.com/abc"}"#,
    )
    .await;
    let url = share_gist_at(&api, "token", "session", "# hi")
        .await
        .unwrap();
    assert_eq!(url, "https://gist.github.com/abc");
}

#[tokio::test]
async fn reports_http_errors() {
    let api = serve("401 Unauthorized", r#"{"message":"Bad credentials"}"#).await;
    let error = share_gist_at(&api, "token", "session", "# hi")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("401"));
}
