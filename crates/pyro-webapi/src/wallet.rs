//! The virtual wallet of Digital Credentials' automation (https://w3c-fedid.github.io/digital-credentials/#automation,
//! WebDriver "Set Virtual Wallet Behavior"): what a browser context's wallet does with a `navigator.credentials.get()` or
//! `create()` request that passed the client's checks. A headless browser has no wallet application to ask and no UI to
//! choose a credential in, so without a virtual wallet the request waits for a choice nobody makes, until its signal
//! aborts (as a WebAuthn request waits for a security key nobody touches); the automation makes the wallet decline,
//! answer, or wait explicitly. It is held per browser context, like the virtual authenticators.

use crate::navigator_extras::ContextServices;

#[derive(Default)]
pub(crate) struct VirtualWallet {
    /// `"decline"`, `"respond"` or `"wait"`; `None` (cleared, and the initial state): no virtual wallet, which waits.
    action: Option<&'static str>,
    protocol: Option<String>,
    response: Option<serde_json::Value>,
}

impl ContextServices {
    /// WebDriver "Set Virtual Wallet Behavior". `respond` needs the protocol it answers and an object response; the
    /// other actions take neither. Errors are WebDriver "invalid argument" messages.
    pub fn set_virtual_wallet(&self, action: &str, protocol: Option<String>, response: Option<serde_json::Value>) -> Result<(), String> {
        let wallet = match action {
            "clear" => VirtualWallet::default(),
            "decline" => VirtualWallet { action: Some("decline"), ..VirtualWallet::default() },
            "wait" => VirtualWallet { action: Some("wait"), ..VirtualWallet::default() },
            "respond" => {
                let protocol = protocol.filter(|p| !p.is_empty()).ok_or("respond needs the protocol the wallet answers")?;
                let response = response.filter(serde_json::Value::is_object).ok_or("respond needs an object response")?;
                VirtualWallet { action: Some("respond"), protocol: Some(protocol), response: Some(response) }
            }
            other => return Err(format!("unknown virtual wallet action '{other}'")),
        };
        *self.ext::<std::cell::RefCell<VirtualWallet>>().borrow_mut() = wallet;
        Ok(())
    }

    /// The wallet's behavior: `(action, protocol, response)`, the action `None` when no virtual wallet is set.
    pub(crate) fn virtual_wallet(&self) -> (Option<&'static str>, Option<String>, Option<serde_json::Value>) {
        let ext = self.ext::<std::cell::RefCell<VirtualWallet>>();
        let wallet = ext.borrow();
        (wallet.action, wallet.protocol.clone(), wallet.response.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn behaviors_validate_and_clear() {
        let services = ContextServices::default();
        assert_eq!(services.virtual_wallet().0, None);
        assert!(services.set_virtual_wallet("respond", None, Some(serde_json::json!({}))).is_err());
        assert!(services.set_virtual_wallet("respond", Some("org-iso-mdoc".into()), Some(serde_json::json!("text"))).is_err());
        assert!(services.set_virtual_wallet("nonsense", None, None).is_err());
        services.set_virtual_wallet("respond", Some("org-iso-mdoc".into()), Some(serde_json::json!({ "a": 1 }))).unwrap();
        let (action, protocol, response) = services.virtual_wallet();
        assert_eq!(action, Some("respond"));
        assert_eq!(protocol.as_deref(), Some("org-iso-mdoc"));
        assert_eq!(response.unwrap()["a"], 1);
        services.set_virtual_wallet("decline", None, None).unwrap();
        assert_eq!(services.virtual_wallet().1, None);
        services.set_virtual_wallet("clear", None, None).unwrap();
        assert_eq!(services.virtual_wallet().0, None);
    }
}
