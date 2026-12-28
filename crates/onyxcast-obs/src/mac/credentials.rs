//! Secrets in the login keychain (`../credentials.rs`), e.g. stream keys, so
//! they never land in a settings file.

use std::io;

use security_framework::item::{ItemClass, ItemSearchOptions, Limit};
use security_framework::passwords::{
    delete_generic_password, get_generic_password, set_generic_password,
};

/// What the keychain lists all of them under.
const SERVICE: &str = "Onyxcast";
/// `errSecItemNotFound`.
const NOT_FOUND: i32 = -25300;

/// Stores `secret` under `target` (e.g. `Onyxcast/stream-key/Default`),
/// replacing an earlier one. An empty secret deletes it.
pub fn store_secret(target: &str, secret: &str) -> io::Result<()> {
    if secret.is_empty() {
        return delete_secret(target);
    }
    set_generic_password(SERVICE, target, secret.as_bytes()).map_err(io::Error::other)
}

/// The secret stored under `target`, or `None` if there is none.
pub fn load_secret(target: &str) -> io::Result<Option<String>> {
    match get_generic_password(SERVICE, target) {
        Ok(secret) => Ok(Some(String::from_utf8_lossy(&secret).into_owned())),
        Err(err) if err.code() == NOT_FOUND => Ok(None),
        Err(err) => Err(io::Error::other(err)),
    }
}

/// Deletes the secret under `target`. Deleting a missing one is fine.
pub fn delete_secret(target: &str) -> io::Result<()> {
    match delete_generic_password(SERVICE, target) {
        Err(err) if err.code() != NOT_FOUND => Err(io::Error::other(err)),
        _ => Ok(()),
    }
}

/// The targets of the secrets stored under names that start with `prefix`,
/// not the secrets themselves.
pub fn list_secrets(prefix: &str) -> io::Result<Vec<String>> {
    let found = ItemSearchOptions::new()
        .class(ItemClass::generic_password())
        .service(SERVICE)
        .load_attributes(true)
        .limit(Limit::All)
        .search();
    let found = match found {
        Ok(found) => found,
        Err(err) if err.code() == NOT_FOUND => return Ok(Vec::new()),
        Err(err) => return Err(io::Error::other(err)),
    };
    // `acct` is the keychain's name for the account.
    Ok((found.iter())
        .filter_map(|item| item.simplify_dict()?.remove("acct"))
        .filter(|target| target.starts_with(prefix))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_by_prefix() {
        let prefix = format!("Onyxcast/test-list/{}/", std::process::id());
        assert_eq!(list_secrets(&prefix).unwrap(), Vec::<String>::new());
        for id in ["a", "b"] {
            store_secret(&format!("{prefix}{id}"), "x").unwrap();
        }
        let mut found = list_secrets(&prefix).unwrap();
        found.sort();
        assert_eq!(found, [format!("{prefix}a"), format!("{prefix}b")]);
        for target in found {
            delete_secret(&target).unwrap();
        }
        assert!(list_secrets(&prefix).unwrap().is_empty());
    }

    #[test]
    fn store_load_delete() {
        let target = format!("Onyxcast/test/{}", std::process::id());
        assert_eq!(load_secret(&target).unwrap(), None);
        store_secret(&target, "live_abc-123").unwrap();
        assert_eq!(
            load_secret(&target).unwrap().as_deref(),
            Some("live_abc-123")
        );
        store_secret(&target, "ünïcode").unwrap();
        assert_eq!(load_secret(&target).unwrap().as_deref(), Some("ünïcode"));
        store_secret(&target, "").unwrap();
        assert_eq!(load_secret(&target).unwrap(), None);
        delete_secret(&target).unwrap();
    }
}
