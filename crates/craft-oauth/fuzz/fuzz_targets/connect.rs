#![no_main]

use craft_oauth::{Error, MAX_PROXY_HEAD, parse_connect_reply};
use libfuzzer_sys::fuzz_target;

// A proxy's answer to a CONNECT request. An accepted head ends with an empty line within what was
// read and within the limit, and a refusal carries an HTTP status that is not a success.
fuzz_target!(|data: &[u8]| {
    match parse_connect_reply(data) {
        Ok(Some(length)) => {
            assert!(length <= data.len() && length <= MAX_PROXY_HEAD);
            assert!(data[..length].ends_with(b"\r\n\r\n"));
        }
        Ok(None) => assert!(data.len() < MAX_PROXY_HEAD),
        Err(Error::ProxyRefused(status)) => assert!((100..600).contains(&status) && !(200..300).contains(&status)),
        Err(error) => assert_eq!(error, Error::ProxyHttp),
    }
});
