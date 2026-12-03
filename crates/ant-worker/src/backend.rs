//! Who the worker's engine works for. Until queen signs a grant for each session (`worker-roles.md`, slice 4)
//! the worker has no right to call a model, so it says so instead of guessing.

use std::path::Path;

use ant_engine::{Assignment, Backend};
use async_trait::async_trait;

pub struct NoGrantBackend;

#[async_trait]
impl Backend for NoGrantBackend {
    async fn assignment(&self, _home: &Path) -> Result<Assignment, String> {
        Err("this worker cannot call a model yet: queen has not given it a grant for this session".to_string())
    }

    fn models(&self) -> (Vec<String>, Option<String>) {
        (Vec::new(), None)
    }
}
