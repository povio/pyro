//! The `BluetoothEmulation` CDP domain backing WebDriver BiDi's `bluetooth.*` commands and events.
//! Simulation state lives on the page's browser context (`pyro_webapi::ContextServices`), while event
//! delivery (`enableEvents` / `disableEvents`) is tracked per CDP session.

use super::{EngineHost, PageCommand};
use crate::msg::{CdpError, CdpResult};
use crate::target::ContextKey;

impl EngineHost {
    pub(super) fn bluetooth_domain(&mut self, action: &str, cmd: &PageCommand<'_, '_>) -> CdpResult<Option<serde_json::Value>> {
        let id = self.pages.get(&cmd.page).ok_or_else(|| CdpError::server("page is gone"))?.id;
        let context = self.thread.browser.page(id).ok_or_else(|| CdpError::server("page is gone"))?.context;
        let services = self.thread.browser.context_services(context).ok_or_else(|| CdpError::server("page is gone"))?;
        let params: serde_json::Value = cmd.command.params()?;
        match action {
            "enableEvents" => {
                self.session_mut(cmd.session_id)?.bluetooth_enabled = true;
                services.bluetooth_emulation_command("enableEvents", &params).map(Some).map_err(CdpError::invalid_params)
            }
            "disableEvents" => {
                self.session_mut(cmd.session_id)?.bluetooth_enabled = false;
                let key = self.pages.get(&cmd.page).map(|p| p.context).ok_or_else(|| CdpError::server("page is gone"))?;
                if self.bluetooth_enabled_in(key) {
                    return Ok(Some(serde_json::json!({})));
                }
                services.bluetooth_emulation_command("disableEvents", &params).map(Some).map_err(CdpError::server)
            }
            "simulateAdapter"
            | "disableSimulation"
            | "simulatePreconnectedPeripheral"
            | "handleRequestDevicePrompt"
            | "simulateGattConnectionResponse"
            | "simulateGattDisconnection"
            | "simulateService"
            | "simulateCharacteristic"
            | "simulateCharacteristicResponse"
            | "simulateDescriptor"
            | "simulateDescriptorResponse" => services
                .bluetooth_emulation_command(action, &params)
                .map(Some)
                .map_err(|msg| {
                    if msg.starts_with("invalid argument:") {
                        CdpError::invalid_params(msg)
                    } else {
                        CdpError::server(msg)
                    }
                }),
            _ => Err(CdpError::unsupported(&cmd.command.method)),
        }
    }

    fn bluetooth_enabled_in(&self, context: ContextKey) -> bool {
        self.pages
            .values()
            .filter(|p| p.context == context)
            .flat_map(|p| p.sessions.iter())
            .any(|s| self.sessions.get(s).is_some_and(|s| s.bluetooth_enabled))
    }

    pub(super) fn bluetooth_release(&self, context: ContextKey, services: &pyro_webapi::ContextServices) {
        if !self.bluetooth_enabled_in(context) {
            let _ = services.bluetooth_emulation_command("disableEvents", &serde_json::json!({}));
            let _ = services.bluetooth_emulation_command("disableSimulation", &serde_json::json!({}));
        }
    }

    pub(super) fn bluetooth_session_gone(&self, page: crate::target::PageKey) {
        let Some(state) = self.pages.get(&page) else { return };
        let Some(services) = self.thread.browser.page(state.id).and_then(|p| self.thread.browser.context_services(p.context)) else {
            return;
        };
        self.bluetooth_release(state.context, &services);
    }

    pub(super) fn flush_bluetooth(&mut self) {
        if !self.sessions.values().any(|s| s.bluetooth_enabled) {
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
            let events = services.take_bluetooth_emulation_events();
            if events.is_empty() {
                continue;
            }
            let sessions: Vec<std::rc::Rc<str>> = self
                .pages
                .values()
                .filter(|p| p.context == context)
                .flat_map(|p| p.sessions.iter())
                .filter(|s| self.sessions.get(&**s).is_some_and(|s| s.bluetooth_enabled))
                .cloned()
                .collect();
            for (method, params) in events {
                self.event_to(&format!("BluetoothEmulation.{method}"), &params, &sessions);
            }
        }
    }
}
