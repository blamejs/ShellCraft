# craft-oauth

`craft-oauth` runs the OAuth 2.0 authorization code flow with PKCE for a desktop app, as
[RFC 8252](https://www.rfc-editor.org/rfc/rfc8252) (OAuth 2.0 for Native Apps) describes: the app
opens the authorization request in the system browser, and the code comes back through a loopback
redirect or is pasted into the app by the user. The provider's endpoints, client id and scopes are
data the caller supplies; the crate holds no provider data.

## Device sign-in

The [OAuth 2.0 device authorization grant](https://www.rfc-editor.org/rfc/rfc8628) lets a user
open a verification page and type a short code. Configure `DeviceEndpoints` with the provider's
device endpoint, token endpoint, verification origin, public client id and scopes. Use
`TokenClient::start_device` with the `https` feature. With another HTTPS client, send
`DeviceEndpoints::authorization_request` and pass its response to `accept_authorization`.

Show `DeviceFlow::verification_uri` and `user_code` together. The verification page must have
the configured HTTPS origin. The device code remains in the flow and its token requests.
Call `poll` with the current monotonic time and wait when it returns `DevicePoll::WaitUntil`.
Send each `DevicePoll::Send` once, with a deadline no later than `expires_at`, and pass the
result to `complete_poll`. Polling starts at the provider interval or five seconds by default.
A slowdown adds five seconds to future intervals and a timeout doubles the interval. Approval
returns tokens. Refusal or expiration ends the flow. To cancel, call `stop` and drop any
outstanding request and transport future.

## The flow

1. `Endpoints::new` checks the provider data: `https` endpoints without a fragment or user
   information, a client id and scopes in the characters RFC 6749 allows, and extra authorization
   parameters that do not replace one the flow sets.
2. `AuthorizationFlow::new` makes a new PKCE code verifier and a new `state` for the flow, each
   from 32 bytes of the operating system's random source, base64url-encoded to 43 characters.
3. `AuthorizationFlow::authorization_url` gives the URL to open in the browser, with
   `response_type=code`, the client id, the redirect URI, the scopes, the `state`, the code
   challenge and `code_challenge_method=S256`
   ([RFC 7636 section 4.3](https://www.rfc-editor.org/rfc/rfc7636#section-4.3)). The challenge is
   `BASE64URL(SHA256(verifier))` (section 4.2); `S256` is the only method the crate sends.
4. The code comes back in one of two ways:
   - `LoopbackListener::bind` listens on `127.0.0.1` and a port the operating system picks, and
     `redirect_uri` gives `http://127.0.0.1:<port><path>`
     ([RFC 8252 section 7.3](https://www.rfc-editor.org/rfc/rfc8252#section-7.3); the address is
     used rather than `localhost`, as section 8.3 recommends). `wait` answers each request and
     returns at the first one whose `state` matches the flow, then closes the listener.
   - `AuthorizationFlow::check_pasted` reads what the user pasted: the redirect URL, its query
     string, or the code and its `state` joined by `#`. Surrounding whitespace is ignored, and
     spaces within the code are preserved. If a paste looks like a query string, such as one
     starting with `code=abc`, `check_pasted` parses it as a query when any of its `state`
     parameters matches the flow's `state`. Otherwise, it takes the text before the last `#`
     as the code only if the text after that `#` matches the flow's `state`. A paste that starts
     with `http://` or `https://` is always read as a redirect URL when it has a `?` before any `#`.
     Otherwise, the text before the last `#` is taken as the code under the same condition.
5. `AuthorizationFlow::token_request` gives the token request: the token endpoint and the form body
   with `grant_type=authorization_code`, the code, the redirect URI, the client id and the code
   verifier ([RFC 7636 section 4.5](https://www.rfc-editor.org/rfc/rfc7636#section-4.5)).
6. `TokenClient::send`, with the `https` feature, posts the request and reads the answer with
   `parse_token_response`. Without the feature, the caller sends the request over its own HTTPS
   client and passes the answer's status and body to `parse_token_response`.

## The `https` feature

`TokenClient::new` takes the provider's allowlist: 1 to 64 hosts, each a DNS name, an IPv4 address
or an IPv6 address, without a port. `send` then:

- refuses a token endpoint whose host is not on the allowlist with `Error::HostNotAllowed`, before
  it opens a connection. Names are compared without regard to ASCII case, and any port is allowed;
- connects to the token endpoint directly, or through the proxy that `TokenClient::with_proxy`
  sets (see below), and checks the server's certificate against the Mozilla root store that
  `webpki-roots` ships, with TLS 1.2 or 1.3 through `rustls` and its `aws-lc-rs` cryptography. In
  TLS 1.3 it offers the server the post-quantum key exchange `X25519MLKEM768` first, then the
  classical ones. A certificate that does not chain to those roots fails with `Error::Tls`;
- sends one HTTP/1.1 `POST` with `Content-Type: application/x-www-form-urlencoded` and
  `Accept: application/json`, and closes the connection after the answer;
- refuses a redirect (any 3xx status) with `Error::Redirect` and does not follow it;
- refuses an answer longer than 64 KiB with `Error::TooLarge`, from its `Content-Length` before
  the body is read, or as soon as the bytes read pass the limit;
- stops when the `deadline` future the caller passes completes, closes the connection and fails
  with `Error::Timeout`. `tokio::time::sleep(duration)` gives a time limit, and a test can pass a
  future it completes itself. A deadline that has already completed fails the call before it opens
  a connection. The system resolver looks up DNS names on the runtime's blocking threads, and a
  lookup that has started runs to its end there after the deadline.

Each `send` sends the request at most once. If an authorization-code exchange fails without a
readable answer, the provider may already have redeemed the code. Start a new `AuthorizationFlow`
in that case. Reusing a code can revoke the tokens issued for it
([RFC 6749 section 4.1.2](https://www.rfc-editor.org/rfc/rfc6749#section-4.1.2)).

For a device-token poll, pass the result to `DeviceFlow::complete_poll`. A timeout while making the
TCP connection or waiting for the result doubles the polling interval if the grant is still active.

`TokenClient::check_host` makes the same host check as `send` without opening a connection, and
fails with `Error::HostNotAllowed` or `Error::Invalid` as `send` would.

### Proxy

The client uses a proxy only when the caller sets one with `TokenClient::with_proxy`; it does not
read `HTTPS_PROXY` or any other environment variable, or the operating system's proxy settings.
`Proxy::new` takes the proxy's host (an IPv4 address, an IPv6 address, or a DNS name of letters,
digits and hyphens in dot-separated labels of at most 63 bytes, at most 253 bytes in all, without a
trailing dot or a number as its last label) and port, and `Proxy::with_basic_auth` adds a user name
and password, each at most 1024 bytes without control characters, and a user name without a colon.
Through a proxy, `send`:

- checks the allowlist against the token endpoint's host, as without a proxy, before it connects
  to the proxy. The proxy's host needs no place on the allowlist;
- sends `CONNECT host:port HTTP/1.1` for the token endpoint, with an IPv6 address in brackets
  ([RFC 9110 section 9.3.6](https://www.rfc-editor.org/rfc/rfc9110#section-9.3.6)), with a
  `Proxy-Authorization: Basic` header when credentials are set
  ([RFC 7617](https://www.rfc-editor.org/rfc/rfc7617)). The connection to the proxy is not
  encrypted, so the proxy and the network to it see the credentials and the endpoint's host and
  port;
- reads the proxy's answer head, at most 8 KiB (`MAX_PROXY_HEAD`) counting any interim 1xx heads
  before it, which it skips ([RFC 9110 section 15.2](https://www.rfc-editor.org/rfc/rfc9110#section-15.2)),
  and runs TLS with the token
  endpoint through the tunnel, checking the endpoint's certificate and name as without a proxy, so
  the proxy does not see the request or the answer;
- returns `Error::Timeout` when the proxy TCP dial reports a timeout during a device-token poll
  or either the request deadline or device grant expiry takes precedence over a failure sending
  `CONNECT`. Other proxy dial failures and failures sending `CONNECT` return `Error::ProxyConnect`
  while the request is active. Pass the result of a device-token poll to `DeviceFlow::complete_poll`,
  which reports `Error::DeviceExpired` if the grant has expired. A final
  response outside the 2xx range returns `Error::ProxyRefused` with its status, including 407 when
  the proxy asks for credentials or 101. `Error::ProxyHttp` means the answer is invalid HTTP, is
  longer than 8 KiB, ends early, or is a 2xx with extra bytes in the same read. On failure the
  token request is never sent. After a successful `CONNECT`, the TLS handshake reads the tunnel.
  Bytes that disrupt the handshake cause `Error::Tls` before the token request is sent.

The proxy's credentials are kept in memory that is cleared when dropped. `Proxy` does not
implement `Debug`, `Display`, `Clone` or `Serialize`, and errors never carry the credentials.

The `testing` feature adds `TokenClient::trusting`, which trusts the certificates a test gives it
instead of the web PKI roots. Release builds leave it off.

## Checks

- The `state` of a redirect or a pasted code is compared with the flow's in constant time. A
  redirect or pasted code without the flow's `state` is refused, including one that carries an
  `error`, so another local process cannot end a sign-in by guessing.
- The loopback listener binds the IPv4 loopback address only. It answers a request for another
  path with `404` and one that is not the flow's redirect with `400` and the failure page, and
  goes on waiting. It reads at most 8 connections at once. When another arrives, it checks the
  oldest for a complete request already available and closes it, so idle connections cannot hold
  up the browser's redirect. A request head
  longer than 8 KiB is refused. Each answer is written without waiting on the browser: as much of
  it as the connection takes at once, after which the connection closes, so a page should stay
  within a few KiB. Dropping the `wait` future cancels the sign-in and closes the listener and
  every connection.
- The endpoints and the redirect URI must be at most 2048 bytes long, with characters outside
  [RFC 3986](https://www.rfc-editor.org/rfc/rfc3986) percent-encoded, and may not have a fragment or
  user information. The endpoints are `https`. A redirect URI is `https`, or `http` on `127.0.0.1`
  or `[::1]` with a port.
- The authorization endpoint's own query and the extra parameters may not hold a parameter the
  flow sets, and no parameter may appear twice. The token endpoint's query may not hold a field the
  token request sends in its body.
- A pasted input longer than 8 KiB, or with control characters or non-ASCII after trimming, is
  refused, as is a redirect that repeats `code`, `state` or `error`. A code must be at most 4096
  bytes of the `VSCHAR` characters of
  [RFC 6749 Appendix A](https://www.rfc-editor.org/rfc/rfc6749#appendix-A).
- A token response is read only when it is a JSON object with an `access_token` and a `token_type`
  of `Bearer`, at most 64 KiB long; `expires_in` must be whole seconds. A refusal gives the OAuth
  `error` code ([RFC 6749 section 5.2](https://www.rfc-editor.org/rfc/rfc6749#section-5.2)), and
  the description is not kept.
- A proxy's answer to `CONNECT` is read only when its head is an `HTTP/1.0` or `HTTP/1.1` status
  line with a status from 100 to 599 and header lines with a colon, each ending in CRLF, without
  other control characters than tabs, and at most 8 KiB long. Reason phrases and header values may
  hold bytes above ASCII.

## Secrets

Authorization codes, code verifiers, `state` values and tokens are kept in types that do not
implement `Debug`, `Display`, `Clone` or `Serialize`, and that clear their memory when dropped, as
do the token request's body, the buffers the listener reads requests into, and the copies of the
request body and the answer that `TokenClient` keeps. The I/O buffers inside `hyper` and `rustls`
are not cleared. Errors never carry any of them. `expose_secret` gives a value to the one place
that has to send it.

## Threads and cost

The crate starts no threads. `LoopbackListener::wait` reads its connections within one future on
the caller's Tokio runtime. Starting a flow reads 64 random bytes and hashes 43 bytes with
SHA-256. Reading a redirect, a pasted code or a token response is linear in its
length, and each is bounded as above. `TokenClient::send` is one future on the caller's Tokio
runtime that drives its own connection; each call opens one TCP connection, runs one TLS handshake
and keeps at most 64 KiB of the answer. Through a proxy, the connection goes to the proxy, and the
`CONNECT` request adds one round trip and a buffer of 8 KiB for the proxy's answer.
`cargo bench -p craft-oauth` prints the time per operation.

## License

MIT OR Apache-2.0.
