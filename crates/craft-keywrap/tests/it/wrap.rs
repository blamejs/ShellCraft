//! Wrapping and unwrapping, every header check, tampering, the byte forms and the hostile-input
//! sweep of every decoder.

use std::convert::Infallible;

use craft_keywrap::{
    Context, DecodeError, ENCAPPED_LEN, Expected, HEADER_LEN, KEY_LEN, KeyError, PUBLIC_KEY_LEN, PublicKey, SecretKey, UnwrapError, WRAP_LEN, Wrap,
    unwrap, wrap,
};
use craft_testkit::hostile::{HammerConfig, hammer};
use rand_core::{TryCryptoRng, TryRng};

/// A deterministic generator for tests: BLAKE3's output stream from a seed.
struct TestRng(blake3::OutputReader);

impl TestRng {
    fn new(seed: u8) -> Self {
        Self(blake3::Hasher::new_derive_key("craft-keywrap tests").update(&[seed]).finalize_xof())
    }
}

impl TryRng for TestRng {
    type Error = Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Infallible> {
        let mut b = [0u8; 4];
        self.0.fill(&mut b);
        Ok(u32::from_le_bytes(b))
    }

    fn try_next_u64(&mut self) -> Result<u64, Infallible> {
        let mut b = [0u8; 8];
        self.0.fill(&mut b);
        Ok(u64::from_le_bytes(b))
    }

    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Infallible> {
        self.0.fill(dst);
        Ok(())
    }
}

impl TryCryptoRng for TestRng {}

const VAULT: [u8; 16] = [0xA5; 16];
const DEVICE: [u8; 16] = [2; 16];
const SUBJECT: [u8; 32] = [7; 32];
const KEY: [u8; KEY_LEN] = [0x42; KEY_LEN];

fn context(epoch: u64) -> Context {
    Context { vault: VAULT, epoch, recipient: DEVICE, subject: SUBJECT }
}

fn expected(min_epoch: u64) -> Expected {
    Expected { vault: VAULT, min_epoch, recipient: DEVICE, subject: SUBJECT }
}

fn device() -> SecretKey {
    SecretKey::from_seed(&[9; KEY_LEN])
}

fn wrapped(epoch: u64) -> Wrap {
    wrap(&mut TestRng::new(1), device().public_key(), &context(epoch), &KEY).unwrap()
}

#[test]
fn a_wrapped_key_opens_with_the_recipients_secret_key() {
    let secret = device();
    let w = wrap(&mut TestRng::new(1), secret.public_key(), &context(3), &KEY).unwrap();
    assert_eq!(*unwrap(&secret, &w, &expected(3)).unwrap(), KEY);
    assert_eq!(w.header().fingerprint, secret.public_key().fingerprint());
}

#[test]
fn the_same_seed_gives_the_same_key_pair_and_another_seed_another() {
    let a = SecretKey::from_seed(&[9; KEY_LEN]);
    let b = SecretKey::from_seed(&[9; KEY_LEN]);
    let c = SecretKey::from_seed(&[10; KEY_LEN]);
    assert_eq!(a.public_key(), b.public_key());
    assert_eq!(a.seed(), &[9; KEY_LEN]);
    assert_ne!(a.public_key(), c.public_key());
    assert_ne!(a.public_key().fingerprint(), c.public_key().fingerprint());
    let generated = SecretKey::generate(&mut TestRng::new(4));
    assert_eq!(SecretKey::from_seed(generated.seed()).public_key(), generated.public_key());
}

#[test]
fn two_wraps_of_one_key_share_no_encapsulation() {
    let secret = device();
    let one = wrap(&mut TestRng::new(1), secret.public_key(), &context(0), &KEY).unwrap();
    let two = wrap(&mut TestRng::new(2), secret.public_key(), &context(0), &KEY).unwrap();
    let (a, b) = (one.to_bytes(), two.to_bytes());
    assert_eq!(a[..HEADER_LEN], b[..HEADER_LEN]);
    let encapped = HEADER_LEN..HEADER_LEN + ENCAPPED_LEN;
    assert_ne!(a[encapped.clone()], b[encapped]);
    assert_eq!(*unwrap(&secret, &two, &expected(0)).unwrap(), KEY);
}

#[test]
fn a_wrap_for_another_vault_recipient_subject_or_key_is_refused_before_it_is_opened() {
    let w = wrapped(3);
    let mut e = expected(3);
    e.vault = [0; 16];
    assert_eq!(unwrap(&device(), &w, &e), Err(UnwrapError::WrongVault));
    let mut e = expected(3);
    e.recipient = [3; 16];
    assert_eq!(unwrap(&device(), &w, &e), Err(UnwrapError::WrongRecipient));
    let mut e = expected(3);
    e.subject = [8; 32];
    assert_eq!(unwrap(&device(), &w, &e), Err(UnwrapError::WrongSubject));
    let other = SecretKey::from_seed(&[10; KEY_LEN]);
    assert_eq!(unwrap(&other, &w, &expected(3)), Err(UnwrapError::WrongKey));
}

#[test]
fn a_wrap_from_an_earlier_epoch_is_refused() {
    let w = wrapped(3);
    assert_eq!(*unwrap(&device(), &w, &expected(2)).unwrap(), KEY);
    assert_eq!(unwrap(&device(), &w, &expected(4)), Err(UnwrapError::StaleEpoch { epoch: 3, min_epoch: 4 }));
}

/// Changes one byte of `w`'s byte form and decodes it again.
fn changed(w: &Wrap, at: usize) -> Wrap {
    let mut bytes = w.to_bytes();
    bytes[at] ^= 1;
    Wrap::from_bytes(&bytes).unwrap()
}

#[test]
fn a_changed_header_does_not_open_even_when_it_matches_what_is_expected() {
    let w = wrapped(3);
    // The last byte of the epoch, changed from 3 to 2, with the expectation lowered to match.
    let epoch_at = 2 + 16 + 7;
    let moved = changed(&w, epoch_at);
    assert_eq!(moved.header().epoch, 2);
    assert_eq!(unwrap(&device(), &moved, &expected(0)), Err(UnwrapError::Open));
    // The subject, with the expectation moved to the changed subject.
    let subject_at = HEADER_LEN - 1;
    let moved = changed(&w, subject_at);
    let mut e = expected(3);
    e.subject = moved.header().subject;
    assert_eq!(unwrap(&device(), &moved, &e), Err(UnwrapError::Open));
}

#[test]
fn a_changed_encapsulation_sealed_key_or_tag_does_not_open() {
    let w = wrapped(3);
    for at in [HEADER_LEN, HEADER_LEN + 600, WRAP_LEN - KEY_LEN - 16 - 1, WRAP_LEN - 16 - 1, WRAP_LEN - 1] {
        assert_eq!(unwrap(&device(), &changed(&w, at), &expected(3)), Err(UnwrapError::Open), "byte {at}");
    }
}

#[test]
fn a_wrap_reads_back_from_its_byte_form() {
    let w = wrapped(3);
    let bytes = w.to_bytes();
    assert_eq!(bytes.len(), WRAP_LEN);
    assert_eq!(Wrap::from_bytes(&bytes).unwrap(), w);
}

#[test]
fn a_short_long_or_unknown_version_wrap_is_refused() {
    let bytes = wrapped(3).to_bytes();
    assert_eq!(Wrap::from_bytes(&bytes[..WRAP_LEN - 1]), Err(DecodeError::Truncated));
    assert_eq!(Wrap::from_bytes(&[]), Err(DecodeError::Truncated));
    let mut long = bytes.clone();
    long.push(0);
    assert_eq!(Wrap::from_bytes(&long), Err(DecodeError::TrailingBytes));
    let mut v2 = bytes;
    v2[1] = 2;
    assert_eq!(Wrap::from_bytes(&v2), Err(DecodeError::UnsupportedVersion(2)));
}

#[test]
fn a_public_key_reads_back_and_a_malformed_one_is_refused() {
    let key = device().public_key().clone();
    assert_eq!(PublicKey::from_bytes(key.as_bytes()).unwrap(), key);
    assert_eq!(PublicKey::from_bytes(&key.as_bytes()[1..]), Err(KeyError::Length(PUBLIC_KEY_LEN - 1)));
    // Every ML-KEM coefficient at its largest 12-bit value is past the modulus.
    let mut bad = *key.as_bytes();
    bad[..1152].fill(0xFF);
    assert_eq!(PublicKey::from_bytes(&bad), Err(KeyError::Invalid));
}

#[test]
fn debug_forms_show_no_secret_bytes() {
    let secret = SecretKey::from_seed(&[0xC3; KEY_LEN]);
    // The messages leave the Debug forms out, so a failing run does not print a leaked secret.
    let shown = format!("{secret:?}");
    assert!(shown.starts_with("SecretKey(Fingerprint("), "the secret key's Debug form does not start with its fingerprint");
    assert!(!shown.contains("195, 195"), "the secret key's Debug form shows its seed");
    let w = wrap(&mut TestRng::new(1), secret.public_key(), &context(0), &KEY).unwrap();
    let shown = format!("{w:?}");
    assert!(!shown.contains("encapped") && !shown.contains("sealed"), "the wrap's Debug form shows its sealed parts");
}

#[test]
fn wraps_survive_hostile_input() {
    let secret = device();
    let seed = wrapped(3).to_bytes();
    hammer(&HammerConfig::new("craft-keywrap wrap", 500), &seed, move |bytes| {
        if let Ok(w) = Wrap::from_bytes(bytes) {
            assert_eq!(Wrap::from_bytes(&w.to_bytes()).as_ref(), Ok(&w));
            if let Ok(key) = unwrap(&secret, &w, &expected(0)) {
                assert_eq!(*key, KEY);
            }
        }
    });
}

#[test]
fn public_keys_survive_hostile_input() {
    let seed = device().public_key().as_bytes().to_vec();
    hammer(&HammerConfig::new("craft-keywrap public key", 500), &seed, |bytes| {
        if let Ok(key) = PublicKey::from_bytes(bytes) {
            assert_eq!(&key.as_bytes()[..], bytes);
        }
    });
}
