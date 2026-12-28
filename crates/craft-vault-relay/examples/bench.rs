//! Prints the time per operation of routing, signing and checking a request.
//!
//! Run with `cargo run --release -p craft-vault-relay --example bench`.

use std::hint::black_box;
use std::time::Instant;

use craft_vault_relay::{Authorization, DeviceId, Endpoint, Environment, ObjectHash, Request, Route, VaultId, Verifier, body_hash, sign};
use ed25519_dalek::SigningKey;

const ROUNDS: u32 = 20_000;

/// Runs `op` `ROUNDS` times and prints the mean time of one run.
fn measure(name: &str, mut op: impl FnMut()) {
    let start = Instant::now();
    for _ in 0..ROUNDS {
        op();
    }
    println!("{name:<32} {:>10.0} ns", start.elapsed().as_nanos() as f64 / f64::from(ROUNDS));
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let key = SigningKey::from_bytes(&[7; 32]);
    let public = key.verifying_key();
    let device = DeviceId::from_bytes([0x11; 16]);
    let route = Route::new(VaultId::from_bytes([0xa7; 16]), Endpoint::GetObject(ObjectHash::of(b"sealed")));
    let path = route.path();
    let entry = vec![0x5a; 4096];
    let request = Request { environment: Environment::Production, host: "vault.example", route: &route, body_hash: body_hash(&entry) };
    let verifier = Verifier::new(Environment::Production, "vault.example")?;
    let header = sign(&key, device, &request, 1_800_000_000, 2)?.header_value();
    let auth = Authorization::parse(&header)?;

    measure("Route::parse", || {
        let _ = black_box(Route::parse(black_box(route.method()), black_box(&path)));
    });
    measure("Authorization::parse", || {
        let _ = black_box(Authorization::parse(black_box(&header)));
    });
    measure("sign (4 KiB body)", || {
        let request = Request { body_hash: body_hash(black_box(&entry)), ..request };
        let _ = black_box(sign(&key, device, &request, 1_800_000_000, 2));
    });
    measure("Verifier::check (4 KiB body)", || {
        let _ = black_box(verifier.check(&route, black_box(&entry), &auth, &public, 1_800_000_000, 1));
    });
    let large = vec![0x5a; craft_vault_relay::auth::MAX_BODY_LEN];
    let request = Request { body_hash: body_hash(&large), ..request };
    let auth = sign(&key, device, &request, 1_800_000_000, 2)?;
    let start = Instant::now();
    let rounds = 200u32;
    for _ in 0..rounds {
        let _ = black_box(verifier.check(&route, black_box(&large), &auth, &public, 1_800_000_000, 1));
    }
    println!("{:<32} {:>10.0} ns", "Verifier::check (1 MiB body)", start.elapsed().as_nanos() as f64 / f64::from(rounds));
    Ok(())
}
