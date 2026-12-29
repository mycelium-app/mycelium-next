#![allow(clippy::unwrap_used)]

use runtime_client::browser::wait_for_return;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

async fn visit(listener: &TcpListener, path: &str) -> String {
    let mut browser = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let request = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    browser.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    browser.read_to_string(&mut answer).await.unwrap();
    answer
}

#[tokio::test]
async fn only_the_return_from_a_sign_in_page_ends_the_wait() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let _silent = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let browser = async {
        let icon = visit(&listener, "/favicon.ico").await;
        assert!(icon.starts_with("HTTP/1.1 404"), "{icon}");
        visit(&listener, "/callback?code=a-code&state=a-state").await
    };
    let (returned, page) = tokio::join!(wait_for_return(&listener), browser);

    assert_eq!(returned.unwrap(), "/callback?code=a-code&state=a-state");
    assert!(page.contains("You can close this page"), "{page}");
}
