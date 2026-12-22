//! The login: a salted challenge, so the password never crosses the wire.

use data_encoding::BASE64;
use ring::digest::{SHA256, digest};
use ring::rand::{SecureRandom, SystemRandom};

/// How long a generated password is. Letters and digits only: people type
/// it into phones, and some clients put it into a URL.
const PASSWORD_LENGTH: usize = 20;

/// Without the ones that look alike (0/O, 1/l/I).
const PASSWORD_CHARS: &[u8] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

/// A new random password; `None` if Windows gives no random numbers.
pub fn new_password() -> Option<String> {
    let random = SystemRandom::new();
    let mut password = String::with_capacity(PASSWORD_LENGTH);
    // Bytes past the last whole round of the characters are left out, so
    // every character is as likely.
    let limit = 256 - 256 % PASSWORD_CHARS.len();
    while password.len() < PASSWORD_LENGTH {
        let mut bytes = [0u8; 32];
        random.fill(&mut bytes).ok()?;
        for byte in bytes.into_iter().map(usize::from).filter(|b| *b < limit) {
            if password.len() < PASSWORD_LENGTH {
                password.push(char::from(PASSWORD_CHARS[byte % PASSWORD_CHARS.len()]));
            }
        }
    }
    Some(password)
}

/// 32 random bytes as base64: a salt or a challenge.
pub(crate) fn nonce() -> Option<String> {
    let mut bytes = [0u8; 32];
    SystemRandom::new().fill(&mut bytes).ok()?;
    Some(BASE64.encode(&bytes))
}

/// What a client that knows `password` answers.
pub(crate) fn answer(password: &str, salt: &str, challenge: &str) -> String {
    let hash = |text: String| BASE64.encode(digest(&SHA256, text.as_bytes()).as_ref());
    let secret = hash(format!("{password}{salt}"));
    hash(format!("{secret}{challenge}"))
}

/// Whether `given` is `expected`, taking the same time wherever they
/// differ.
pub(crate) fn matches(given: &str, expected: &str) -> bool {
    given.len() == expected.len()
        && (given.bytes().zip(expected.bytes())).fold(0, |all, (a, b)| all | (a ^ b)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The documentation's example values; the answer was worked out with
    /// Node's `crypto`.
    #[test]
    fn answers_as_the_protocol_says() {
        let salt = "lM1GncleQOaCu9lT1yeUZhFYnqhsLLP1G5lAGo3ixaI=";
        let challenge = "+IxH4CnCiqpX1rM9scsNynZzbOe4KhDeYcTNS3PDaeY=";
        assert_eq!(
            answer("supersecretpassword", salt, challenge),
            "1Ct943GAT+6YQUUX47Ia/ncufilbe6+oD6lY+5kaCu4="
        );
    }

    #[test]
    fn compares_whole_answers() {
        assert!(matches("abc", "abc"));
        assert!(!matches("abd", "abc"));
        assert!(!matches("ab", "abc"));
        assert!(!matches("", "abc"));
    }

    #[test]
    fn passwords_are_random_and_typable() {
        let (a, b) = (new_password().unwrap(), new_password().unwrap());
        assert_ne!(a, b);
        assert_eq!(a.len(), PASSWORD_LENGTH);
        assert!(a.bytes().all(|c| PASSWORD_CHARS.contains(&c)));
        assert_ne!(nonce(), nonce());
    }
}
