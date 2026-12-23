//! Bounded, versioned payload for one profile and origin in a native vault.
//! Only the OS provides encryption. Never serialize a request or a choice.

use super::{Error, Login, Snapshot, Uuid, Zeroizing};

const VERSION: &[u8] = b"EK\x02";
const LIMIT: usize = 4096;

impl Snapshot {
    #[cfg(test)]
    pub(super) fn encode(&self) -> Result<Zeroizing<Vec<u8>>, Error> {
        self.validate()?;
        // Reserve once so no reallocation abandons plaintext.
        let mut bytes = Zeroizing::new(Vec::with_capacity(LIMIT));
        bytes.extend_from_slice(VERSION);
        bytes.extend_from_slice(self.revision.as_bytes());
        let count = u16::try_from(self.accounts.len()).map_err(|_| Error::Unavailable)?;
        bytes.extend_from_slice(&count.to_be_bytes());
        for account in &self.accounts {
            for field in [account.label.as_bytes(), account.password.as_bytes()] {
                if field.len().saturating_add(2) > LIMIT - bytes.len() {
                    return Err(Error::Unavailable);
                }
                bytes.extend_from_slice(&(field.len() as u16).to_be_bytes());
                bytes.extend_from_slice(field);
            }
        }
        Ok(bytes)
    }

    pub(super) fn decode(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() > LIMIT {
            return Err(Error::Unavailable);
        }
        let mut rest = bytes.strip_prefix(VERSION).ok_or(Error::Unavailable)?;
        let revision = Uuid::from_bytes(take(&mut rest)?);
        let count = u16::from_be_bytes(take(&mut rest)?);
        let mut accounts = Vec::new();
        for _ in 0..count {
            accounts.push(Login {
                label: field(&mut rest)?.to_owned(),
                password: Zeroizing::new(field(&mut rest)?.to_owned()),
            });
        }
        if !rest.is_empty() {
            return Err(Error::Unavailable);
        }
        let snapshot = Self { revision, accounts };
        snapshot.validate()?;
        Ok(snapshot)
    }
}

fn take<const N: usize>(rest: &mut &[u8]) -> Result<[u8; N], Error> {
    let (chunk, tail) = rest.split_first_chunk().ok_or(Error::Unavailable)?;
    *rest = tail;
    Ok(*chunk)
}

fn field<'a>(rest: &mut &'a [u8]) -> Result<&'a str, Error> {
    let len = u16::from_be_bytes(take(rest)?);
    let value = rest
        .split_off(..usize::from(len))
        .ok_or(Error::Unavailable)?;
    std::str::from_utf8(value).map_err(|_| Error::Unavailable)
}

#[test]
fn roundtrip_and_reject_truncation_corruption_and_oversize() {
    let mut original = Snapshot {
        revision: Uuid::new_v4(),
        accounts: vec![Login {
            label: "synthetic 🔑".into(),
            password: Zeroizing::new("test\0value".into()),
        }],
    };
    let mut bytes = original.encode().unwrap();
    let decoded = Snapshot::decode(&bytes).unwrap();
    assert_eq!(decoded.revision, original.revision);
    assert_eq!(decoded.accounts.len(), 1);
    assert!(decoded.accounts[0].label == original.accounts[0].label);
    assert!(decoded.accounts[0].password == original.accounts[0].password);
    for end in 0..bytes.len() {
        assert!(Snapshot::decode(&bytes[..end]).is_err());
    }
    bytes.push(0);
    assert!(Snapshot::decode(&bytes).is_err());
    bytes.pop();
    *bytes.last_mut().unwrap() = 0xff;
    assert!(Snapshot::decode(&bytes).is_err());
    original.accounts[0].password = Zeroizing::new("x".repeat(LIMIT));
    assert!(original.encode().is_err());
}
