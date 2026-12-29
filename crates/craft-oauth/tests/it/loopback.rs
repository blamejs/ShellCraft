//! The loopback listener against a browser played by raw HTTP requests.

use std::future::{Future, poll_fn};
use std::io::Write;
use std::pin::pin;
use std::task::Poll;

use craft_oauth::{AuthorizationFlow, Error, LoopbackListener, MAX_CONNECTIONS, MAX_REQUEST_HEAD, Pages, parse_token_response};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::support::{ScriptedServer, endpoints, get, param, port, send, target};

fn pages() -> Pages {
    Pages::new("<p>signed in</p>", "<p>not this sign-in</p>")
}

#[tokio::test]
async fn the_redirect_is_answered_redeemed_and_the_port_closes() {
    let listener = LoopbackListener::bind("/callback").await.unwrap();
    let redirect_uri = listener.redirect_uri().to_owned();
    let port = port(&redirect_uri);
    assert!(port != 0 && redirect_uri.ends_with("/callback"), "{redirect_uri}");
    let flow = AuthorizationFlow::new(endpoints(), &redirect_uri).unwrap();
    let mut server = ScriptedServer::default();
    let issued = server.authorize(&flow.authorization_url());

    let pages = pages();
    let wait = listener.wait(&flow, &pages);
    let request = get(target(&issued.redirect_url()));
    let browser = send(port, &request);
    let (code, response) = tokio::join!(wait, browser);
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n") && response.ends_with("<p>signed in</p>"), "{response}");
    assert!(response.contains("Cache-Control: no-store\r\n"), "{response}");

    let request = flow.token_request(code.unwrap());
    let (status, body) = server.redeem(&request);
    assert!(parse_token_response(status, &body).is_ok());
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err(), "the listener still accepts after the redirect");
}

#[tokio::test]
async fn requests_that_are_not_this_flows_redirect_leave_it_waiting() {
    let listener = LoopbackListener::bind("/callback").await.unwrap();
    let port = port(listener.redirect_uri());
    let flow = AuthorizationFlow::new(endpoints(), listener.redirect_uri()).unwrap();
    let state = param(&flow.authorization_url(), "state").unwrap();
    let other = param(&AuthorizationFlow::new(endpoints(), listener.redirect_uri()).unwrap().authorization_url(), "state").unwrap();
    let pages = pages();
    let wait = listener.wait(&flow, &pages);
    let browser = async {
        let refused = [
            (get("/favicon.ico"), "404"),
            (get("/callback?code=abc"), "400"),
            (get(&format!("/callback?code=abc&state={other}")), "400"),
            (get(&format!("/callback?error=access_denied&state={other}")), "400"),
            (format!("POST /callback?code=abc&state={state} HTTP/1.1\r\n\r\n"), "400"),
            (format!("GET http://127.0.0.1/callback?code=abc&state={state} HTTP/1.1\r\n\r\n"), "400"),
            (format!("GET /callback?code=abc&state={state}&state={state} HTTP/1.1\r\n\r\n"), "400"),
            // One byte longer than the longest head, all of it read, so the close does not reset.
            (format!("GET /callback?{} HTTP/1.1\r\n\r\n", "a".repeat(MAX_REQUEST_HEAD + 1 - 27)), "400"),
        ];
        for (request, status) in refused {
            let response = send(port, &request).await;
            assert!(response.starts_with(&format!("HTTP/1.1 {status} ")), "{}: {response}", &request[..30]);
        }
        send(port, &get(&format!("/callback?code=abc&state={state}"))).await
    };
    let (code, response) = tokio::join!(wait, browser);
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    assert_eq!(code.unwrap().expose_secret(), "abc");
}

#[tokio::test]
async fn an_error_redirect_for_this_flow_ends_the_wait() {
    let listener = LoopbackListener::bind("/cb").await.unwrap();
    let port = port(listener.redirect_uri());
    let flow = AuthorizationFlow::new(endpoints(), listener.redirect_uri()).unwrap();
    let state = param(&flow.authorization_url(), "state").unwrap();
    let pages = pages();
    let request = get(&format!("/cb?error=access_denied&state={state}"));
    let (result, response) = tokio::join!(listener.wait(&flow, &pages), send(port, &request));
    assert!(matches!(result, Err(Error::Denied(code)) if code.as_str() == "access_denied"));
    assert!(response.starts_with("HTTP/1.1 400 ") && response.ends_with("<p>not this sign-in</p>"), "{response}");
}

#[tokio::test]
async fn silent_connections_do_not_hold_up_the_redirect() {
    let listener = LoopbackListener::bind("/callback").await.unwrap();
    let port = port(listener.redirect_uri());
    let flow = AuthorizationFlow::new(endpoints(), listener.redirect_uri()).unwrap();
    let state = param(&flow.authorization_url(), "state").unwrap();
    let pages = pages();
    let wait = listener.wait(&flow, &pages);
    let browser = async {
        // One more silent connection than the listener reads at once: the oldest is closed.
        let mut silent = Vec::new();
        for _ in 0..=MAX_CONNECTIONS {
            silent.push(TcpStream::connect(("127.0.0.1", port)).await.unwrap());
        }
        let mut byte = [0u8; 1];
        assert_eq!(silent[0].read(&mut byte).await.unwrap_or(0), 0, "the oldest silent connection was not closed");
        let response = send(port, &get(&format!("/callback?code=abc&state={state}"))).await;
        (response, silent)
    };
    let (code, (response, _silent)) = tokio::join!(wait, browser);
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    assert!(code.is_ok());
}

#[tokio::test]
async fn a_flood_of_connections_keeps_the_reads_at_the_limit() {
    let listener = LoopbackListener::bind("/callback").await.unwrap();
    let port = port(listener.redirect_uri());
    let flow = AuthorizationFlow::new(endpoints(), listener.redirect_uri()).unwrap();
    let state = param(&flow.authorization_url(), "state").unwrap();
    // Connections that are all waiting before the listener first runs, the redirect last.
    let mut flood: Vec<_> = (0..4 * MAX_CONNECTIONS).map(|_| std::net::TcpStream::connect(("127.0.0.1", port)).unwrap()).collect();
    flood.last_mut().unwrap().write_all(get(&format!("/callback?code=abc&state={state}")).as_bytes()).unwrap();
    let pages = pages();
    let mut wait = pin!(listener.wait(&flow, &pages));
    let metrics = tokio::runtime::Handle::current().metrics();
    let code = loop {
        let polled = poll_fn(|cx| Poll::Ready(wait.as_mut().poll(cx))).await;
        // Admission checks the number of active reads inside the listener. The runtime task
        // count also stays bounded while pending and newly accepted sockets are processed.
        assert!(metrics.num_alive_tasks() <= MAX_CONNECTIONS + 1, "{} reads are kept", metrics.num_alive_tasks());
        match polled {
            Poll::Ready(code) => break code,
            Poll::Pending => tokio::task::yield_now().await,
        }
    };
    assert_eq!(code.unwrap().expose_secret(), "abc");
}

#[tokio::test]
async fn a_browser_that_does_not_read_the_page_does_not_hold_up_the_code() {
    let listener = LoopbackListener::bind("/callback").await.unwrap();
    let port = port(listener.redirect_uri());
    let flow = AuthorizationFlow::new(endpoints(), listener.redirect_uri()).unwrap();
    let state = param(&flow.authorization_url(), "state").unwrap();
    // A page far larger than a socket's buffers, sent to a client that never reads it.
    let pages = Pages::new("x".repeat(64 * 1024 * 1024), "");
    let mut browser = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    browser.write_all(get(&format!("/callback?code=abc&state={state}")).as_bytes()).await.unwrap();
    let code = listener.wait(&flow, &pages).await;
    assert_eq!(code.unwrap().expose_secret(), "abc");
    drop(browser);
}

#[tokio::test]
async fn another_redirect_uri_or_a_path_a_browser_rewrites_is_refused() {
    let listener = LoopbackListener::bind("/callback").await.unwrap();
    let flow = AuthorizationFlow::new(endpoints(), "http://127.0.0.1:9/callback").unwrap();
    assert!(matches!(listener.wait(&flow, &pages()).await, Err(Error::RedirectMismatch)));
    // Paths a browser would send back in another form, which would never match.
    for path in ["callback", "/cb?x=1", "/oauth/../callback", "/./callback", "/a//b", "/a/", "/a%2Fb", "/a\\b", "/caf\u{e9}"] {
        assert!(matches!(LoopbackListener::bind(path).await, Err(Error::Invalid(_))), "{path}");
    }
    for path in ["/", "/callback", "/oauth/code-1.cb_~"] {
        assert!(LoopbackListener::bind(path).await.is_ok(), "{path}");
    }
}
