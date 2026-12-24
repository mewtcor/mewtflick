// 4-digit profile PINs, shared by the server's profiles (profiles.rs) and the desktop app's local ones (core.rs): a PIN is kept only as
// a salted PBKDF2-SHA256 hash ("pbkdf2-sha256$rounds$salt$hash", hex), and five wrong tries in a row make that profile wait 30 seconds.
use ring::{pbkdf2, rand::SecureRandom};
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::time::{Duration, Instant};

const ROUNDS: u32 = 20_000; // a 4-digit PIN has only 10,000 values, so the hash is a courtesy and the try limit is the real guard
pub const MAX_TRIES: u32 = 5;
pub const TRY_WAIT: Duration = Duration::from_secs(30);

pub fn hex(b: &[u8]) -> String { b.iter().map(|x| format!("{x:02x}")).collect() }
fn unhex(s: &str) -> Option<Vec<u8>> { (s.len() % 2 == 0).then(|| (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect::<Option<Vec<u8>>>()).flatten() }

pub fn valid(p: &str) -> bool { p.len() == 4 && p.bytes().all(|b| b.is_ascii_digit()) }

/// A PIN's stored form: a random salt and its PBKDF2-SHA256 hash.
pub fn hash(pin: &str) -> String {
    let mut salt = [0u8; 16];
    let _ = ring::rand::SystemRandom::new().fill(&mut salt);
    let mut out = [0u8; 32];
    pbkdf2::derive(pbkdf2::PBKDF2_HMAC_SHA256, NonZeroU32::new(ROUNDS).unwrap(), &salt, pin.as_bytes(), &mut out);
    format!("pbkdf2-sha256${ROUNDS}${}${}", hex(&salt), hex(&out))
}

pub fn matches(stored: &str, pin: &str) -> bool {
    let parts: Vec<&str> = stored.split('$').collect();
    let [kind, rounds, salt, hash] = parts[..] else { return false };
    let (Some(rounds), Some(salt), Some(hash)) = (rounds.parse().ok().and_then(NonZeroU32::new), unhex(salt), unhex(hash)) else { return false };
    kind == "pbkdf2-sha256" && valid(pin) && pbkdf2::verify(pbkdf2::PBKDF2_HMAC_SHA256, rounds, &salt, pin.as_bytes(), &hash).is_ok()
}

pub fn valid_record(s: &str) -> bool { s.split('$').count() == 4 && s.starts_with("pbkdf2-sha256$") }

/// "1234" hashed, "" or nothing for no PIN, anything else refused.
pub fn new_pin(v: Option<&str>) -> Result<Option<String>, String> {
    match v {
        None | Some("") => Ok(None),
        Some(p) if valid(p) => Ok(Some(hash(p))),
        Some(_) => Err("A PIN is 4 digits".into()),
    }
}

/// Wrong PINs in a row per profile, and when the last one came.
#[derive(Default)]
pub struct Tries(HashMap<String, (u32, Instant)>);

impl Tries {
    /// Checks one try for profile `id`: `ok` says whether it was right (only asked when the profile is not waiting).
    pub fn check(&mut self, id: &str, ok: impl FnOnce() -> bool) -> Result<(), String> {
        if let Some((n, at)) = self.0.get(id) {
            if *n >= MAX_TRIES && at.elapsed() < TRY_WAIT { return Err(format!("Too many wrong PINs: try again in {} seconds", (TRY_WAIT - at.elapsed()).as_secs() + 1)) }
        }
        if ok() { self.0.remove(id); return Ok(()) }
        let n = self.0.get(id).map_or(0, |t| if t.0 >= MAX_TRIES { 0 } else { t.0 }) + 1;
        self.0.insert(id.to_string(), (n, Instant::now()));
        Err(if n >= MAX_TRIES { format!("Wrong PIN. Try again in {} seconds", TRY_WAIT.as_secs()) } else { "Wrong PIN".into() })
    }

    pub fn forget(&mut self, id: &str) { self.0.remove(id); }

    #[cfg(test)]
    pub fn age(&mut self, id: &str, by: Duration) { if let Some(t) = self.0.get_mut(id) { t.1 -= by } }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_are_hashed_and_checked() {
        let h = hash("0420");
        assert!(valid_record(&h) && !h.contains("0420"));
        assert!(matches(&h, "0420") && !matches(&h, "0421") && !matches("junk", "0420"));
        assert_ne!(hash("0420"), h, "salted");
        assert!(valid("0007") && !valid("123") && !valid("12345") && !valid("12a4"));
        assert_eq!(new_pin(Some("")), Ok(None));
        assert!(new_pin(Some("12")).is_err() && new_pin(Some("1234")).unwrap().is_some());
    }

    #[test]
    fn wrong_pins_make_the_profile_wait() {
        let mut t = Tries::default();
        for _ in 0..MAX_TRIES - 1 { assert_eq!(t.check("a", || false), Err("Wrong PIN".into())) }
        assert!(t.check("a", || false).unwrap_err().contains("30 seconds"));
        assert!(t.check("a", || true).unwrap_err().starts_with("Too many"), "even the right PIN waits");
        assert_eq!(t.check("b", || true), Ok(()), "other profiles are not held up");
        t.age("a", TRY_WAIT);
        assert_eq!(t.check("a", || true), Ok(()));
        assert!(t.0.is_empty());
    }
}
