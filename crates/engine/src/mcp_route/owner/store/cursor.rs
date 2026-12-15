//! Stateless continuations. The enclosing set supplies both deadlines, so
//! renewing it also renews outstanding cursors without tracking retries.
use super::{Credential, Error, Generation, Handle, Session, Store};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use mcp::working_sets::PREFIX;
use ring::aead::{self, Aad, LessSafeKey, Nonce, UnboundKey};
use std::{ops::Range, sync::Arc};

pub(in crate::mcp_route::owner) struct Selection {
    pub handle: Handle,
    pub range: Range<usize>,
    pub next: Option<String>,
    pub tags: Arc<[String]>,
}

impl Handle {
    pub(in crate::mcp_route::owner) fn uri(self) -> String {
        format!("{PREFIX}{}", B64.encode(self.0))
    }
}

const VERSION: u8 = 1;

struct Cipher {
    key: LessSafeKey,
    aad: [u8; 64],
    handle: Handle,
    generation: Generation,
}

impl Cipher {
    fn new(
        store: &Store,
        owner: &Credential,
        handle: Handle,
        generation: Generation,
    ) -> Result<Self, Error> {
        let mut aad = [0; 64];
        aad[..32].copy_from_slice(&handle.0);
        let mut digest = blake3::Hasher::new_keyed(&store.key);
        digest.update(owner.binding.as_bytes());
        super::field(&mut digest, owner.principal.issuer());
        super::field(&mut digest, owner.principal.subject());
        aad[32..].copy_from_slice(digest.finalize().as_bytes());
        let key = blake3::derive_key("MokeQL working set cursor v1", &store.key);
        let key =
            UnboundKey::new(&aead::CHACHA20_POLY1305, &key).map_err(|_| Error::Unavailable)?;
        Ok(Self {
            key: LessSafeKey::new(key),
            aad,
            handle,
            generation,
        })
    }

    fn seal(&self, ordinal: usize, size: usize) -> Result<String, Error> {
        let nonce: [u8; 12] = rand::random();
        let mut bytes = self.handle.0.to_vec();
        for value in [
            ordinal as u64,
            size as u64,
            self.generation.metadata,
            self.generation.epoch,
        ] {
            bytes.extend_from_slice(&value.to_be_bytes());
        }
        self.key
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(self.aad),
                &mut bytes,
            )
            .map_err(|_| Error::Unavailable)?;
        let encoded = B64.encode([&[VERSION][..], &nonce, &bytes].concat());
        Ok(format!("{}?cursor={encoded}", self.handle.uri()))
    }

    fn open(&self, token: &str, size: usize) -> Option<usize> {
        let mut wire = [0; 1 + 12 + 64 + 16];
        if B64.decode_slice(token, &mut wire).ok()? != wire.len() || wire[0] != VERSION {
            return None;
        }
        let nonce = Nonce::try_assume_unique_for_key(&wire[1..13]).ok()?;
        let bytes = self
            .key
            .open_in_place(nonce, Aad::from(self.aad), &mut wire[13..])
            .ok()?;
        if bytes[..32] != self.handle.0
            || bytes[40..48] != (size as u64).to_be_bytes()
            || bytes[48..56] != self.generation.metadata.to_be_bytes()
            || bytes[56..] != self.generation.epoch.to_be_bytes()
        {
            return None;
        }
        usize::try_from(u64::from_be_bytes(bytes[32..40].try_into().ok()?)).ok()
    }
}

impl Store {
    /// Authorize and resolve model tags without extending either deadline.
    /// The subsequent read or removal independently checks the same binding.
    pub(in crate::mcp_route::owner) fn select(
        &self,
        generation: Generation,
        owner: &Credential,
        session: &Session,
        uri: &str,
        drop_set: bool,
    ) -> Result<Selection, Error> {
        let suffix = uri.strip_prefix(PREFIX).ok_or(Error::NotFound)?;
        let (id, cursor) = match suffix.split_once("?cursor=") {
            Some(_) if drop_set => return Err(Error::NotFound),
            Some((id, cursor)) => (id, Some(cursor)),
            None => (suffix, None),
        };
        let mut handle = Handle([0; 32]);
        if B64.decode_slice(id, &mut handle.0) != Ok(32) {
            return Err(Error::NotFound);
        }
        let (rows, size, tags) = self.access(generation, owner, session, handle, |slots, i| {
            let entry = &slots[i];
            (entry.rows, entry.page_size, entry.tags.clone())
        })?;
        let cipher = Cipher::new(self, owner, handle, generation)?;
        let start = match cursor {
            None => 0,
            Some(token) => cipher
                .open(token, size)
                .filter(|&n| n < rows)
                .ok_or(Error::NotFound)?,
        };
        let end = start.saturating_add(size).min(rows);
        let next = (!drop_set && end < rows)
            .then(|| cipher.seal(end, size))
            .transpose()?;
        Ok(Selection {
            handle,
            range: start..end,
            next,
            tags,
        })
    }
}
