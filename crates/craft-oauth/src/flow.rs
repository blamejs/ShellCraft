//! One sign-in: the authorization request, the check of the redirect, and the token request.

use zeroize::Zeroizing;

use crate::endpoints::{Endpoints, check_url};
use crate::error::{Error, Field};
use crate::pkce::{code_challenge, new_verifier};
use crate::redirect::{Callback, parse_pasted};
use crate::secret::{AuthorizationCode, CodeVerifier, State, random_token};
use crate::text::is_path_and_query;
use crate::token::TokenRequest;

/// One run of the authorization code flow with PKCE.
///
/// [`AuthorizationFlow::new`] makes a new code verifier and `state` for each flow, so a code or a
/// redirect from one flow cannot be used in another. Open [`AuthorizationFlow::authorization_url`]
/// in the system browser, take the code from [`crate::LoopbackListener::wait`] or
/// [`AuthorizationFlow::check_pasted`], and redeem it with [`AuthorizationFlow::token_request`],
/// which uses the verifier up.
pub struct AuthorizationFlow {
    endpoints: Endpoints,
    redirect_uri: String,
    verifier: CodeVerifier,
    state: State,
}

impl AuthorizationFlow {
    /// Starts a flow whose redirect goes to `redirect_uri`: a [`crate::LoopbackListener`]'s
    /// [`redirect_uri`](crate::LoopbackListener::redirect_uri), or the `https` page on which the
    /// provider shows the code for the user to paste.
    ///
    /// An `http` redirect URI is accepted only on the loopback addresses `127.0.0.1` and `[::1]`
    /// with a port in decimal without leading zeros (RFC 8252 section 7.3). A redirect URI with a
    /// fragment, user information, or a character or percent escape RFC 3986 does not allow is
    /// refused.
    pub fn new(endpoints: Endpoints, redirect_uri: &str) -> Result<Self, Error> {
        check_redirect_uri(redirect_uri)?;
        Ok(Self { endpoints, redirect_uri: redirect_uri.to_owned(), verifier: new_verifier()?, state: State::new(random_token()?) })
    }

    /// The redirect URI the flow was started with.
    pub fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    /// The URL to open in the system browser: the authorization endpoint with `response_type=code`,
    /// the client id, the redirect URI, the scopes, the `state`, the `S256` code challenge, and the
    /// provider's extra parameters (RFC 6749 section 4.1.1, RFC 7636 section 4.3).
    pub fn authorization_url(&self) -> String {
        let base = self.endpoints.authorize_url();
        let mut query = form_urlencoded::Serializer::new(String::new());
        query.append_pair("response_type", "code");
        query.append_pair("client_id", self.endpoints.client_id());
        query.append_pair("redirect_uri", &self.redirect_uri);
        if !self.endpoints.scopes().is_empty() {
            query.append_pair("scope", &self.endpoints.scopes().join(" "));
        }
        query.append_pair("state", self.state.as_str());
        query.append_pair("code_challenge", &code_challenge(self.verifier.expose_secret()));
        query.append_pair("code_challenge_method", "S256");
        for (name, value) in self.endpoints.extra() {
            query.append_pair(name, value);
        }
        // The query starts at the first `?`; a later `?` is part of it.
        let joiner = match base.split_once('?') {
            None => "?",
            Some((_, query)) if query.is_empty() || query.ends_with('&') => "",
            Some(_) => "&",
        };
        format!("{base}{joiner}{}", query.finish())
    }

    /// Reads a code the user pasted: the whole redirect URL, its query string, or the code and its
    /// `state` joined by `#`, with surrounding whitespace ignored. A code without this flow's
    /// `state` is refused. Inner spaces are preserved; control characters and non-ASCII remaining
    /// after trimming are refused.
    pub fn check_pasted(&self, input: &str) -> Result<AuthorizationCode, Error> {
        parse_pasted(input, &self.state)?.accept(&self.state)
    }

    /// Checks a redirect against this flow's `state` and returns its code.
    pub(crate) fn accept(&self, callback: Callback) -> Result<AuthorizationCode, Error> {
        callback.accept(&self.state)
    }

    /// The token request that redeems `code` (RFC 6749 section 4.1.3), with the code verifier
    /// (RFC 7636 section 4.5). It ends the flow.
    pub fn token_request(self, code: AuthorizationCode) -> TokenRequest {
        let fields = [
            ("grant_type", "authorization_code"),
            ("code", code.expose_secret()),
            ("redirect_uri", self.redirect_uri.as_str()),
            ("client_id", self.endpoints.client_id()),
            ("code_verifier", self.verifier.expose_secret()),
        ];
        // Each byte encodes to at most three, so the buffer never grows and leaves no copy of the
        // code or the verifier behind in freed memory.
        let capacity = fields.iter().map(|(name, value)| name.len() + 2 + 3 * value.len()).sum();
        let mut body = Zeroizing::new(String::with_capacity(capacity));
        let mut form = form_urlencoded::Serializer::new(&mut *body);
        for (name, value) in fields {
            form.append_pair(name, value);
        }
        form.finish();
        TokenRequest::new(self.endpoints.token_url().to_owned(), body)
    }
}

/// An `https` URL, or an `http` URL on a loopback IP address with a nonzero decimal port written
/// without a sign or leading zeros, as [`crate::LoopbackListener`] writes its own. Either is an
/// absolute URI without a fragment (RFC 6749 section 3.1.2).
fn check_redirect_uri(uri: &str) -> Result<(), Error> {
    let loopback = ["http://127.0.0.1:", "http://[::1]:"].into_iter().find_map(|prefix| uri.strip_prefix(prefix));
    let Some(rest) = loopback else { return check_url(uri, Field::RedirectUri) };
    let port = rest.split(['/', '?']).next().unwrap_or_default();
    let usable = port.bytes().all(|byte| byte.is_ascii_digit())
        && !port.starts_with('0')
        && port.parse::<u16>().is_ok()
        && is_path_and_query(&rest[port.len()..])
        && uri.len() <= 2048;
    if usable { Ok(()) } else { Err(Error::Invalid(Field::RedirectUri)) }
}
