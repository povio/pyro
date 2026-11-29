//! `Pyro.setVirtualWalletBehavior`: the Digital Credentials virtual wallet of the page's browser context
//! (`pyro_webapi::ContextServices::set_virtual_wallet`), which `navigator.credentials.get()` / `create()` consult in place
//! of a wallet application Pyro does not have. Chrome has no CDP method for it (its WebDriver command is carried out
//! inside chromedriver), so this one is Pyro's; the WebDriver command "Set Virtual Wallet Behavior" is made of it
//! (bench/wpt/td/wallet.mjs).

use serde::Deserialize;

use super::{EngineHost, PageCommand};
use crate::msg::{CdpError, CdpResult};

impl EngineHost {
    pub(super) fn virtual_wallet(&self, cmd: &PageCommand<'_, '_>) -> CdpResult<Option<serde_json::Value>> {
        #[derive(Deserialize)]
        struct P {
            action: String,
            protocol: Option<String>,
            response: Option<serde_json::Value>,
        }
        let p: P = cmd.command.params()?;
        let id = self.pages.get(&cmd.page).ok_or_else(|| CdpError::server("page is gone"))?.id;
        let context = self.thread.browser.page(id).ok_or_else(|| CdpError::server("page is gone"))?.context;
        let services = self.thread.browser.context_services(context).ok_or_else(|| CdpError::server("page is gone"))?;
        services.set_virtual_wallet(&p.action, p.protocol, p.response).map_err(CdpError::invalid_params)?;
        Ok(Some(serde_json::json!({})))
    }
}
