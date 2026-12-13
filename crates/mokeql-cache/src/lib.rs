//! Opt-in result cache shared by frontends. No raw identity survives a lookup.
use http::HeaderMap;
use serde_json::Value;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Bypass {
    MissingHeader,
    TooLarge,
    Capacity,
    NoCache,
    NoEpoch,
    Superseded,
    InvalidKey,
    Error,
    Partial,
}

/// The operation includes the frontend and output format. Arguments are decoded
/// values, never locations, JSON-RPC ids or raw request text.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Key {
    digest: [u8; 32],
    write_epoch: u64,
}

impl Key {
    pub fn new<'a>(
        generation: u64,
        write_epoch: u64,
        operation: &str,
        arguments: &Value,
        role: &str,
        variables: &impl serde::Serialize,
        names: impl IntoIterator<Item = &'a str>,
        headers: &HeaderMap,
    ) -> Result<Self, Bypass> {
        let mut hash = blake3::Hasher::new();
        hash.update(&generation.to_le_bytes());
        let mut field = |bytes: &[u8]| {
            hash.update(&bytes.len().to_le_bytes());
            hash.update(bytes);
        };
        field(operation.as_bytes());
        // SessionVariables is a BTreeMap and serde retains Parsed vs Unparsed.
        field(role.as_bytes());
        field(&serde_json::to_vec(variables).map_err(|_| Bypass::InvalidKey)?);
        let mut arguments = arguments.clone();
        arguments.sort_all_objects();
        field(&serde_json::to_vec(&arguments).expect("arguments are JSON"));
        for name in names {
            let values = headers.get_all(name);
            let count = values.iter().count();
            if count == 0 {
                return Err(Bypass::MissingHeader);
            }
            field(name.to_ascii_lowercase().as_bytes());
            field(&count.to_le_bytes());
            for value in values {
                field(value.as_bytes());
            }
        }
        Ok(Self {
            digest: *hash.finalize().as_bytes(),
            write_epoch,
        })
    }
}

mod store;
pub use store::*;
