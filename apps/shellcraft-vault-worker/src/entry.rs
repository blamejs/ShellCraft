//! [`VaultEntries`]: the relay's reader of the vault log's entries, format version 1.
//!
//! An entry is a 176-byte header, a 64-byte Ed25519 signature, then the body. The header holds,
//! big-endian and in this order: the format version (`u16`, 1), the kind (`u16`: 1 adds a device,
//! 2 holds a version of an item, 3 sets the recovery key, 4 deletes early versions of an item),
//! the vault id (16 bytes), the entry's position (`u64`), the previous entry's hash (32 bytes),
//! the signing device's id (16 bytes), the time in milliseconds
//! (`u64`), the item id (16 bytes), the item's counter (`u64`), the hash of the item's key-wrap set
//! (32 bytes), the body's hash (32 bytes) and the body's length (`u32`).
//!
//! - The body is at most 64 KiB, and its length is the one the header gives.
//! - The body hash is BLAKE3 in key-derivation mode with the context `craft-vault entry body v1`.
//! - The signature covers `craft-vault entry signature v1`, a NUL byte, and the header.
//! - The entry's hash is BLAKE3 in key-derivation mode with the context
//!   `craft-vault entry hash v1`, over the header and the signature.
//! - A device-add entry's body is the new device's id, signing key and wrapping key. A recovery
//!   entry's body holds just the wrapping key. The relay keeps wrapping keys as opaque bytes.
//! - A delete entry's body is the big-endian `u64` sequence below which the item's versions are deleted.
//!   The sequence is from 1 through the delete entry's own position. The counter and wrap-set hash are zero.
//!
//! The reader checks each body's hash and length. Key entries reserve the item fields as zero,
//! and a recovery key follows the vault's initial device at position one. It reads no clock
//! and allocates one buffer per signature check.

use craft_vault_relay::{DeviceId, EntryFormat, EntryView, VaultId};
use ed25519_dalek::{Signature, VerifyingKey};

/// The entry format version the reader reads.
pub const FORMAT_VERSION: u16 = 1;

/// The length of an entry's header in bytes.
pub const HEADER_LEN: usize = 176;

/// The length of an entry's signature in bytes.
pub const SIGNATURE_LEN: usize = 64;

/// The longest body, in bytes.
pub const MAX_BODY: usize = 64 * 1024;

/// The kind of an entry that adds a device.
pub const KIND_DEVICE_ADD: u16 = 1;

/// The kind of an entry that holds a version of an item.
pub const KIND_ITEM: u16 = 2;

/// The kind of an entry that sets the recovery key.
pub const KIND_RECOVERY_KEY: u16 = 3;
/// The kind of an entry that deletes early versions of an item.
const KIND_DELETE: u16 = 4;

const WRAP_KEY_LEN: usize = 1216;

/// The length of a device-add entry's body.
pub const DEVICE_ADD_BODY_LEN: usize = 16 + 32 + WRAP_KEY_LEN;

/// What the signature covers before the header.
pub const SIGNATURE_CONTEXT: &[u8] = b"craft-vault entry signature v1\0";

/// The key-derivation context of an entry's hash.
pub const ENTRY_HASH_CONTEXT: &str = "craft-vault entry hash v1";

/// The key-derivation context of a body's hash.
pub const BODY_HASH_CONTEXT: &str = "craft-vault entry body v1";

/// The vault log's entries, format version 1.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VaultEntries;

impl EntryFormat for VaultEntries {
    fn read(&self, entry: &[u8]) -> Option<EntryView> {
        let (header, rest) = entry.split_first_chunk::<HEADER_LEN>()?;
        let (signature, body) = rest.split_first_chunk::<SIGNATURE_LEN>()?;
        let mut fields = &header[..];
        let version = u16::from_be_bytes(take(&mut fields)?);
        let kind = u16::from_be_bytes(take(&mut fields)?);
        let vault = VaultId::from_bytes(take(&mut fields)?);
        let position = u64::from_be_bytes(take(&mut fields)?);
        let previous: [u8; 32] = take(&mut fields)?;
        let device = DeviceId::from_bytes(take(&mut fields)?);
        let _time: [u8; 8] = take(&mut fields)?;
        let item: [u8; 16] = take(&mut fields)?;
        let counter: [u8; 8] = take(&mut fields)?;
        let wrap_set: [u8; 32] = take(&mut fields)?;
        let body_hash: [u8; 32] = take(&mut fields)?;
        let body_len = usize::try_from(u32::from_be_bytes(take(&mut fields)?)).ok()?;
        if version != FORMAT_VERSION || body_len != body.len() || body_len > MAX_BODY || blake3::derive_key(BODY_HASH_CONTEXT, body) != body_hash {
            return None;
        }
        if matches!(kind, KIND_DEVICE_ADD | KIND_RECOVERY_KEY) && (item != [0; 16] || counter != [0; 8] || wrap_set != [0; 32]) {
            return None;
        }
        let added = match kind {
            KIND_DEVICE_ADD => {
                let (id, rest) = <&[u8; DEVICE_ADD_BODY_LEN]>::try_from(body).ok()?.split_first_chunk::<16>()?;
                let (key, _) = rest.split_first_chunk::<32>()?;
                Some((DeviceId::from_bytes(*id), *key))
            }
            KIND_ITEM => None,
            KIND_RECOVERY_KEY if position == 1 && body.len() == WRAP_KEY_LEN => None,
            KIND_DELETE => {
                let below = u64::from_be_bytes(body.try_into().ok()?);
                if counter != [0; 8] || wrap_set != [0; 32] || !(1..=position).contains(&below) {
                    return None;
                }
                None
            }
            _ => return None,
        };
        let mut hasher = blake3::Hasher::new_derive_key(ENTRY_HASH_CONTEXT);
        hasher.update(header);
        hasher.update(signature);
        Some(EntryView { vault, position, previous, hash: *hasher.finalize().as_bytes(), device, added })
    }

    fn signed_by(&self, entry: &[u8], key: &VerifyingKey) -> bool {
        let Some((header, rest)) = entry.split_first_chunk::<HEADER_LEN>() else { return false };
        let Some((signature, _)) = rest.split_first_chunk::<SIGNATURE_LEN>() else { return false };
        let message = [SIGNATURE_CONTEXT, &header[..]].concat();
        key.verify_strict(&message, &Signature::from_bytes(signature)).is_ok()
    }
}

/// The next `N` bytes of `fields`.
fn take<const N: usize>(fields: &mut &[u8]) -> Option<[u8; N]> {
    let (first, rest) = fields.split_first_chunk::<N>()?;
    *fields = rest;
    Some(*first)
}
