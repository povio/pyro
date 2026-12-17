//! The `FedCm` domain (Chrome's, which WebDriver's FedCM extension commands are implemented with): the
//! dialog a FedCM request shows (account chooser, auto re-authentication notice, "log in" and error dialogs) is
//! answered by the automation. The state is the page's browser context's (`pyro_webapi::ContextServices`), so
//! every page and frame of it shares one dialog, as one browser does.
//!
//! Commands: `enable` (`disableRejectionDelay`), `disable`, `selectAccount`, `clickDialogButton`,
//! `dismissDialog` (`triggerCooldown`), `resetCooldown`; `openUrl` is refused (this browser opens no windows
//! for the dialog's links). Events: `dialogShown` (the dialog's type, title and accounts) and `dialogClosed`.
//!
//! `enable` is per CDP session: only an enabled session receives the events, and only a dialog shown after the
//! domain was enabled is announced. The context's rejection delay setting returns to its default when the last
//! enabled session of the context disables the domain, detaches or closes.

use super::{EngineHost, PageCommand};
use crate::msg::{CdpError, CdpResult};
use crate::target::ContextKey;

impl EngineHost {
    pub(super) fn fedcm_domain(&mut self, action: &str, cmd: &PageCommand<'_, '_>) -> CdpResult<Option<serde_json::Value>> {
        let id = self.pages.get(&cmd.page).ok_or_else(|| CdpError::server("page is gone"))?.id;
        let context = self.thread.browser.page(id).ok_or_else(|| CdpError::server("page is gone"))?.context;
        let services = self.thread.browser.context_services(context).ok_or_else(|| CdpError::server("page is gone"))?;
        let params: serde_json::Value = cmd.command.params()?;
        match action {
            "enable" => {
                self.session_mut(cmd.session_id)?.fedcm_enabled = true;
                services.fedcm_command("enable", &params).map(Some).map_err(CdpError::invalid_params)
            }
            "disable" => {
                self.session_mut(cmd.session_id)?.fedcm_enabled = false;
                // Other sessions of the context keep the domain.
                let key = self.pages.get(&cmd.page).map(|p| p.context).ok_or_else(|| CdpError::server("page is gone"))?;
                if self.fedcm_enabled_in(key) {
                    return Ok(Some(serde_json::json!({})));
                }
                services.fedcm_command("disable", &params).map(Some).map_err(CdpError::server)
            }
            _ if !self.sessions.get(cmd.session_id).is_some_and(|s| s.fedcm_enabled) => {
                Err(CdpError::server("FedCm has not been enabled for this session"))
            }
            "selectAccount" | "clickDialogButton" | "dismissDialog" | "resetCooldown" | "openUrl" => {
                services.fedcm_command(action, &params).map(Some).map_err(CdpError::server)
            }
            _ => Err(CdpError::unsupported(&cmd.command.method)),
        }
    }

    /// A session of one of `context`'s pages has the FedCm domain enabled.
    fn fedcm_enabled_in(&self, context: ContextKey) -> bool {
        self.pages
            .values()
            .filter(|p| p.context == context)
            .flat_map(|p| p.sessions.iter())
            .any(|s| self.sessions.get(s).is_some_and(|s| s.fedcm_enabled))
    }

    /// The last enabled session of `context` is gone: the automation's settings go with it.
    pub(super) fn fedcm_release(&self, context: ContextKey, services: &pyro_webapi::ContextServices) {
        if !self.fedcm_enabled_in(context) {
            let _ = services.fedcm_command("disable", &serde_json::json!({}));
        }
    }

    /// A session that had the domain enabled detached from `page`.
    pub(super) fn fedcm_session_gone(&self, page: crate::target::PageKey) {
        let Some(state) = self.pages.get(&page) else { return };
        let Some(services) = self.thread.browser.page(state.id).and_then(|p| self.thread.browser.context_services(p.context)) else {
            return;
        };
        self.fedcm_release(state.context, &services);
    }

    /// The `FedCm.dialogShown` and `dialogClosed` events a FedCM request raised, to the sessions that enabled
    /// the domain (those of the context's pages).
    pub(super) fn flush_fedcm(&mut self) {
        if !self.sessions.values().any(|s| s.fedcm_enabled) {
            return;
        }
        let mut seen: Vec<ContextKey> = Vec::new();
        let keys: Vec<(crate::target::PageKey, ContextKey)> = self.pages.iter().map(|(k, p)| (*k, p.context)).collect();
        for (page, context) in keys {
            if seen.contains(&context) {
                continue;
            }
            seen.push(context);
            let Some(id) = self.pages.get(&page).map(|p| p.id) else { continue };
            let Some(services) = self.thread.browser.page(id).and_then(|p| self.thread.browser.context_services(p.context)) else {
                continue;
            };
            let events = services.take_fedcm_events();
            if events.is_empty() {
                continue;
            }
            let sessions: Vec<std::rc::Rc<str>> = self
                .pages
                .values()
                .filter(|p| p.context == context)
                .flat_map(|p| p.sessions.iter())
                .filter(|s| self.sessions.get(&**s).is_some_and(|s| s.fedcm_enabled))
                .cloned()
                .collect();
            for (method, params) in events {
                self.event_to(&format!("FedCm.{method}"), &params, &sessions);
            }
        }
    }
}
