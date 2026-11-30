//! Where the sign-in's refresh token is kept.
//!
//! The core never talks to an operating-system credential store itself. A
//! front-end that has one (the desktop app uses the system keychain) gives
//! the core a [`TokenStore`] with [`use_token_store`]. Without one the token
//! lives in memory for the life of the process, which is what a script or a
//! server that signs in on every start wants.

use std::sync::{Arc, Mutex, RwLock};

/// Keeps one secret: the refresh token ant-queen's sign-in returned.
pub trait TokenStore: Send + Sync {
    /// The saved token, or `None` when there is none (or it cannot be read).
    fn load(&self) -> Option<String>;
    /// Saves, or replaces, the token.
    fn save(&self, token: &str) -> Result<(), String>;
    /// Removes the token. Removing one that is not there is not an error.
    fn clear(&self) -> Result<(), String>;
}

/// A store that keeps the token in memory only.
#[derive(Debug, Default)]
pub struct MemoryTokenStore(Mutex<Option<String>>);

impl MemoryTokenStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn slot(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl TokenStore for MemoryTokenStore {
    fn load(&self) -> Option<String> {
        self.slot().clone()
    }

    fn save(&self, token: &str) -> Result<(), String> {
        *self.slot() = Some(token.to_owned());
        Ok(())
    }

    fn clear(&self) -> Result<(), String> {
        *self.slot() = None;
        Ok(())
    }
}

static STORE: RwLock<Option<Arc<dyn TokenStore>>> = RwLock::new(None);

/// Makes `store` the place the refresh token is kept, from now on. Call it
/// once at start-up, before signing in.
pub fn use_token_store(store: Arc<dyn TokenStore>) {
    *STORE.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(store);
}

/// The store in use: the one given to [`use_token_store`], else a memory one.
pub(crate) fn current() -> Arc<dyn TokenStore> {
    if let Some(s) = STORE.read().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref() {
        return s.clone();
    }
    let mut w = STORE.write().unwrap_or_else(std::sync::PoisonError::into_inner);
    w.get_or_insert_with(|| Arc::new(MemoryTokenStore::new())).clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_store_round_trip() {
        let s = MemoryTokenStore::new();
        assert_eq!(s.load(), None);
        s.save("a").unwrap();
        s.save("b").unwrap();
        assert_eq!(s.load().as_deref(), Some("b"));
        s.clear().unwrap();
        s.clear().unwrap();
        assert_eq!(s.load(), None);
    }
}
