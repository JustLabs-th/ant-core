//! ant-drones' backend for the engine: the person who signed in with the company's SSO, and
//! ant-queen as the only place model requests go. All of it is `ant_core::company`.

use std::path::Path;

use ant_core::company;
use ant_core::{McpManager, PermissionMode};
use ant_engine::{Assignment, Backend};
use async_trait::async_trait;

pub struct CompanyBackend;

#[async_trait]
impl Backend for CompanyBackend {
    async fn assignment(&self, home: &Path) -> Result<Assignment, String> {
        let config = company::Config::load()?;
        let saved = company::current(home).ok_or("Sign in with your company account to use Ant Code.")?;
        let model = company::models().1.ok_or("ant-queen gives your account no models; ask the gateway admin for an access policy.")?;
        let model_info = company::model_info(&model);
        Ok(Assignment {
            client: company::client(&config, home),
            context_window: config.context_window,
            model,
            model_info,
            rules: company::client_config().unwrap_or_default(),
            who: company::render_profile(&saved.profile),
        })
    }

    fn models(&self) -> (Vec<String>, Option<String>) {
        company::models()
    }

    fn allowed_mode(&self, wanted: PermissionMode) -> PermissionMode {
        company::allowed_mode(wanted)
    }

    fn connector_server(&self) -> Option<&'static str> {
        Some(company::MCP_SERVER)
    }

    async fn add_connectors(&self, manager: &mut McpManager, home: &Path) {
        company::add_mcp(manager, home).await;
    }
}
