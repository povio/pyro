//! Context-scoped Web Bluetooth simulation hub (`ContextServices`) backing both the Web Bluetooth
//! API (`bluetooth.rs` / `bluetooth.js`) and the CDP `BluetoothEmulation` domain (for WebDriver
//! BiDi `bluetooth.*` testdriver automation).

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use base64::Engine as _;
use pyro_js::{Persistent, WeakRealm};
use rustc_hash::FxHashMap;
use serde_json::{json, Value as Json};

use crate::navigator_extras::ContextServices;
use crate::page::PageDom;

const BASE_SUFFIX: &str = "-0000-1000-8000-00805f9b34fb";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AdapterState {
    Absent,
    PoweredOff,
    PoweredOn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlocklistRule {
    Exclude,
    ExcludeReads,
    ExcludeWrites,
}

fn uuid_alias(alias: u32) -> String {
    format!("{alias:08x}{BASE_SUFFIX}")
}

fn service_blocklist(uuid: &str) -> Option<BlocklistRule> {
    if uuid == uuid_alias(0x1812) // human_interface_device
        || uuid == "611c954a-263b-4f4a-aab6-01ddb953f985" // WPT blocklist_test_service_uuid
        || uuid == "00001530-1212-efde-1523-785feabcd123"
        || uuid == "f000ffc0-0451-4000-b000-000000000000"
        || uuid == "00060000-f8ce-11e4-abf4-0002a5d5c51b"
    {
        Some(BlocklistRule::Exclude)
    } else {
        None
    }
}

fn characteristic_blocklist(uuid: &str) -> Option<BlocklistRule> {
    if uuid == uuid_alias(0x2a25) {
        // serial_number_string
        Some(BlocklistRule::Exclude)
    } else if uuid == uuid_alias(0x2a02) || uuid == uuid_alias(0x2a03) {
        // gap.peripheral_privacy_flag, gap.reconnection_address
        Some(BlocklistRule::ExcludeWrites)
    } else if uuid == "bad1c9a2-9a5b-4015-8b60-1579bbbf2135" {
        // WPT blocklist_exclude_reads_characteristic_uuid
        Some(BlocklistRule::ExcludeReads)
    } else {
        None
    }
}

fn descriptor_blocklist(uuid: &str) -> Option<BlocklistRule> {
    if uuid == "bad2ddcf-60db-45cd-bef9-fd72b153cf7c" {
        // WPT blocklist_test_descriptor_uuid
        Some(BlocklistRule::Exclude)
    } else if uuid == "bad3ec61-3cc3-4954-9702-7977df514114" {
        // WPT blocklist_exclude_reads_descriptor_uuid
        Some(BlocklistRule::ExcludeReads)
    } else if uuid == uuid_alias(0x2902) || uuid == uuid_alias(0x2903) {
        // gatt.client_characteristic_configuration, gatt.server_characteristic_configuration
        Some(BlocklistRule::ExcludeWrites)
    } else {
        None
    }
}

pub(crate) fn is_manufacturer_data_blocklisted(company: u16, prefix: &[u8], mask: &[u8]) -> bool {
    // Apple iBeacon prefix [0x02, 0x15] under company 0x004C.
    if company != 0x004c {
        return false;
    }
    let blocked = [0x02u8, 0x15u8];
    if prefix.len() < blocked.len() {
        return false;
    }
    (0..blocked.len()).all(|i| {
        let m = mask.get(i).copied().unwrap_or(0xff);
        (prefix[i] & m) == (blocked[i] & m)
    })
}

#[derive(Clone, Debug, Default)]
pub(crate) struct CharacteristicProps {
    pub broadcast: bool,
    pub read: bool,
    pub write_without_response: bool,
    pub write: bool,
    pub notify: bool,
    pub indicate: bool,
    pub authenticated_signed_writes: bool,
    pub reliable_write: bool,
    pub writable_auxiliaries: bool,
}

impl CharacteristicProps {
    fn from_json(v: &Json) -> Result<Self, String> {
        let Some(obj) = v.as_object() else {
            return Err("invalid argument: characteristicProperties must be an object".to_owned());
        };
        let flag = |k: &str| -> Result<bool, String> {
            match obj.get(k) {
                None | Some(Json::Null) => Ok(false),
                Some(Json::Bool(b)) => Ok(*b),
                _ => Err(format!("invalid argument: characteristicProperties.{k} must be boolean")),
            }
        };
        Ok(Self {
            broadcast: flag("broadcast")?,
            read: flag("read")?,
            write_without_response: flag("writeWithoutResponse")?,
            write: flag("write")?,
            notify: flag("notify")?,
            indicate: flag("indicate")?,
            authenticated_signed_writes: flag("authenticatedSignedWrites")?,
            reliable_write: flag("reliableWrite")?,
            writable_auxiliaries: flag("writableAuxiliaries")?,
        })
    }

    fn to_json(&self) -> Json {
        json!({
            "broadcast": self.broadcast,
            "read": self.read,
            "writeWithoutResponse": self.write_without_response,
            "write": self.write,
            "notify": self.notify,
            "indicate": self.indicate,
            "authenticatedSignedWrites": self.authenticated_signed_writes,
            "reliableWrite": self.reliable_write,
            "writableAuxiliaries": self.writable_auxiliaries,
        })
    }
}

#[derive(Clone, Debug)]
struct SimDescriptor {
    uuid: String,
    removed: bool,
}

#[derive(Clone, Debug)]
struct SimCharacteristic {
    uuid: String,
    properties: CharacteristicProps,
    descriptors: Vec<SimDescriptor>,
    removed: bool,
}

#[derive(Clone, Debug)]
struct SimService {
    uuid: String,
    characteristics: Vec<SimCharacteristic>,
    removed: bool,
}

#[derive(Clone, Debug)]
struct SimPeripheral {
    id: String,
    address: String,
    name: Option<String>,
    manufacturer_data: Vec<(u16, Vec<u8>)>,
    known_service_uuids: Vec<String>,
    connected: bool,
    has_bearer: bool,
    conn_gen: u64,
    services: Vec<SimService>,
}

#[derive(Clone, Debug)]
struct GrantedDevice {
    id: String,
    address: String,
    name: Option<String>,
    allowed_services: Vec<String>,
}

#[derive(Clone, Debug)]
struct PromptDevice {
    id: String,
    address: String,
    name: Option<String>,
}

struct PendingPrompt {
    prompt_id: String,
    op_id: u64,
    page: Weak<PageDom>,
    origin: String,
    devices: Vec<PromptDevice>,
    allowed_services: Vec<String>,
}

struct PendingConnection {
    op_id: u64,
    page: Weak<PageDom>,
    address: String,
}

struct PendingCharOp {
    op_id: u64,
    page: Weak<PageDom>,
    address: String,
    service_uuid: String,
    characteristic_uuid: String,
    op_type: String,
}

struct PendingDescOp {
    op_id: u64,
    page: Weak<PageDom>,
    address: String,
    service_uuid: String,
    characteristic_uuid: String,
    descriptor_uuid: String,
    op_type: String,
}

struct RealmListener {
    page_id: u64,
    page: Weak<PageDom>,
    realm: WeakRealm,
    callback: Persistent,
}

struct RequestOptions {
    filters: Vec<ScanFilter>,
    exclusion_filters: Vec<ScanFilter>,
    accept_all_devices: bool,
    optional_services: Vec<String>,
}

struct ScanFilter {
    services: Option<Vec<String>>,
    name: Option<String>,
    name_prefix: Option<String>,
    manufacturer_data: Vec<MfgFilter>,
    service_data: Vec<ServiceDataFilter>,
}

struct MfgFilter {
    company_identifier: u16,
    data_prefix: Vec<u8>,
    mask: Vec<u8>,
}

#[allow(dead_code)]
struct ServiceDataFilter {
    service: String,
    data_prefix: Vec<u8>,
    mask: Vec<u8>,
}

fn json_bytes(v: &Json) -> Vec<u8> {
    v.as_array()
        .map(|a| a.iter().filter_map(|x| x.as_u64().map(|n| n as u8)).collect())
        .unwrap_or_default()
}

fn parse_scan_filter(v: &Json) -> Option<ScanFilter> {
    let obj = v.as_object()?;
    let services = obj.get("services").and_then(|s| s.as_array()).map(|arr| {
        arr.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect()
    });
    let name = obj.get("name").and_then(|s| s.as_str()).map(str::to_owned);
    let name_prefix = obj.get("namePrefix").and_then(|s| s.as_str()).map(str::to_owned);
    let manufacturer_data = obj
        .get("manufacturerData")
        .and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|m| {
                    Some(MfgFilter {
                        company_identifier: m.get("companyIdentifier")?.as_u64()? as u16,
                        data_prefix: m.get("dataPrefix").map(json_bytes).unwrap_or_default(),
                        mask: m.get("mask").map(json_bytes).unwrap_or_default(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let service_data = obj
        .get("serviceData")
        .and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|s| {
                    Some(ServiceDataFilter {
                        service: s.get("service")?.as_str()?.to_owned(),
                        data_prefix: s.get("dataPrefix").map(json_bytes).unwrap_or_default(),
                        mask: s.get("mask").map(json_bytes).unwrap_or_default(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(ScanFilter { services, name, name_prefix, manufacturer_data, service_data })
}

fn parse_request_options(json_str: &str) -> Result<RequestOptions, String> {
    let v: Json = serde_json::from_str(json_str).map_err(|e| e.to_string())?;
    let obj = v.as_object().ok_or("invalid RequestDeviceOptions")?;
    let filters = obj
        .get("filters")
        .and_then(|a| a.as_array())
        .map(|a| a.iter().filter_map(parse_scan_filter).collect())
        .unwrap_or_default();
    let exclusion_filters = obj
        .get("exclusionFilters")
        .and_then(|a| a.as_array())
        .map(|a| a.iter().filter_map(parse_scan_filter).collect())
        .unwrap_or_default();
    let accept_all_devices = obj.get("acceptAllDevices").and_then(|b| b.as_bool()).unwrap_or(false);
    let optional_services = obj
        .get("optionalServices")
        .and_then(|a| a.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect())
        .unwrap_or_default();
    Ok(RequestOptions { filters, exclusion_filters, accept_all_devices, optional_services })
}

/// Per-BrowserContext Web Bluetooth simulation state.
#[derive(Default)]
pub(crate) struct BluetoothState {
    listening: bool,
    adapter: Option<AdapterState>,
    next_id: u64,
    peripherals: FxHashMap<String, SimPeripheral>,
    granted: FxHashMap<(String, String), GrantedDevice>,
    pending_prompts: Vec<PendingPrompt>,
    pending_connections: Vec<PendingConnection>,
    pending_char_ops: Vec<PendingCharOp>,
    pending_desc_ops: Vec<PendingDescOp>,
    listeners: Vec<RealmListener>,
    events: Vec<(&'static str, Json)>,
}

impl BluetoothState {
    fn next_seq(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn emit(&mut self, method: &'static str, params: Json) {
        if self.listening {
            self.events.push((method, params));
        }
    }

    fn find_or_id(&mut self, address: &str) -> String {
        if let Some(p) = self.peripherals.get(address) {
            return p.id.clone();
        }
        format!("dvc-{}", self.next_seq())
    }

    fn post_to_page(&mut self, page: &Weak<PageDom>, msg: Json) {
        let Some(p) = page.upgrade() else { return };
        if p.is_disposed() {
            return;
        }
        let pid = p.id();
        self.listeners.retain(|l| l.page.strong_count() > 0 && l.realm.upgrade().is_some());
        for l in &self.listeners {
            if l.page_id == pid {
                let wr = l.realm.clone();
                let cb = l.callback.clone();
                let payload = msg.to_string();
                p.post_task(Box::new(move || call_js_listener(&wr, &cb, &payload)));
            }
        }
    }

    fn broadcast(&mut self, msg: Json) {
        self.listeners.retain(|l| l.page.strong_count() > 0 && l.realm.upgrade().is_some());
        let payload = msg.to_string();
        for l in &self.listeners {
            if let Some(p) = l.page.upgrade() {
                if !p.is_disposed() {
                    let wr = l.realm.clone();
                    let cb = l.callback.clone();
                    let text = payload.clone();
                    p.post_task(Box::new(move || call_js_listener(&wr, &cb, &text)));
                }
            }
        }
    }

    fn reject_all_pending(&mut self) {
        let prompts = std::mem::take(&mut self.pending_prompts);
        for p in prompts {
            self.post_to_page(
                &p.page,
                json!({ "kind": "op", "opId": p.op_id, "ok": false, "name": "NotFoundError", "message": "User cancelled the requestDevice() chooser." }),
            );
        }
        let conns = std::mem::take(&mut self.pending_connections);
        for c in conns {
            self.post_to_page(
                &c.page,
                json!({ "kind": "op", "opId": c.op_id, "ok": false, "name": "NetworkError", "message": "Connection failed." }),
            );
        }
        let cops = std::mem::take(&mut self.pending_char_ops);
        for c in cops {
            self.post_to_page(
                &c.page,
                json!({ "kind": "op", "opId": c.op_id, "ok": false, "name": "NetworkError", "message": "GATT Server is disconnected." }),
            );
        }
        let dops = std::mem::take(&mut self.pending_desc_ops);
        for d in dops {
            self.post_to_page(
                &d.page,
                json!({ "kind": "op", "opId": d.op_id, "ok": false, "name": "NetworkError", "message": "GATT Server is disconnected." }),
            );
        }
    }

    fn reject_pending_for_address(&mut self, address: &str) {
        let mut rest_conns = Vec::new();
        for c in std::mem::take(&mut self.pending_connections) {
            if c.address == address {
                self.post_to_page(
                    &c.page,
                    json!({ "kind": "op", "opId": c.op_id, "ok": false, "name": "NetworkError", "message": "Connection failed." }),
                );
            } else {
                rest_conns.push(c);
            }
        }
        self.pending_connections = rest_conns;

        let mut rest_cops = Vec::new();
        for c in std::mem::take(&mut self.pending_char_ops) {
            if c.address == address {
                self.post_to_page(
                    &c.page,
                    json!({ "kind": "op", "opId": c.op_id, "ok": false, "name": "NetworkError", "message": "GATT Server is disconnected." }),
                );
            } else {
                rest_cops.push(c);
            }
        }
        self.pending_char_ops = rest_cops;

        let mut rest_dops = Vec::new();
        for d in std::mem::take(&mut self.pending_desc_ops) {
            if d.address == address {
                self.post_to_page(
                    &d.page,
                    json!({ "kind": "op", "opId": d.op_id, "ok": false, "name": "NetworkError", "message": "GATT Server is disconnected." }),
                );
            } else {
                rest_dops.push(d);
            }
        }
        self.pending_desc_ops = rest_dops;
    }

    fn disconnect_address(&mut self, address: &str) {
        let was_connected = if let Some(p) = self.peripherals.get_mut(address) {
            let prev = p.connected;
            p.connected = false;
            p.has_bearer = false;
            p.conn_gen += 1;
            prev
        } else {
            false
        };
        let gen = self.peripherals.get(address).map_or(0, |p| p.conn_gen);
        self.reject_pending_for_address(address);
        if was_connected {
            self.broadcast(json!({ "kind": "disconnected", "address": address, "connGen": gen }));
        }
    }
}

fn call_js_listener(wr: &WeakRealm, cb: &Persistent, payload: &str) {
    let Some(realm) = wr.upgrade() else { return };
    let Ok(s) = realm.scope() else { return };
    let val = cb.get(&s);
    if let Some(func) = val.as_object() {
        let _ = func.call(None, &[s.string(payload)]);
    }
}

fn state(services: &ContextServices) -> Rc<RefCell<BluetoothState>> {
    services.ext::<RefCell<BluetoothState>>()
}

fn matches_bytes(actual: &[u8], prefix: &[u8], mask: &[u8]) -> bool {
    if actual.len() < prefix.len() {
        return false;
    }
    for i in 0..prefix.len() {
        let m = mask.get(i).copied().unwrap_or(0xff);
        if (actual[i] & m) != (prefix[i] & m) {
            return false;
        }
    }
    true
}

fn matches_filter(p: &SimPeripheral, f: &ScanFilter) -> bool {
    if let Some(ref svcs) = f.services {
        if !svcs.iter().all(|u| p.known_service_uuids.contains(u)) {
            return false;
        }
    }
    if let Some(ref name) = f.name {
        if p.name.as_deref() != Some(name.as_str()) {
            return false;
        }
    }
    if let Some(ref prefix) = f.name_prefix {
        if !p.name.as_deref().is_some_and(|n| n.starts_with(prefix.as_str())) {
            return false;
        }
    }
    for mf in &f.manufacturer_data {
        let ok = p
            .manufacturer_data
            .iter()
            .any(|(id, bytes)| *id == mf.company_identifier && matches_bytes(bytes, &mf.data_prefix, &mf.mask));
        if !ok {
            return false;
        }
    }
    if !f.service_data.is_empty() {
        return false;
    }
    true
}

fn gatt_error_name_and_message(code: i64) -> (&'static str, String) {
    match code {
        0 => ("", String::new()),
        0x01 | 0x06 | 0x07 | 0x0a | 0x0b => ("NotSupportedError", format!("GATT Error (0x{code:02x}).")),
        0x02 | 0x03 | 0x05 | 0x08 | 0x0c | 0x0f => ("SecurityError", format!("GATT Error (0x{code:02x}).")),
        0x0d => ("InvalidModificationError", "GATT Error: Invalid attribute value length.".to_owned()),
        _ => ("NotSupportedError", format!("GATT operation failed (code {code}).")),
    }
}

fn parse_adapter_state(s: &str) -> Result<AdapterState, String> {
    match s {
        "absent" => Ok(AdapterState::Absent),
        "powered-off" => Ok(AdapterState::PoweredOff),
        "powered-on" => Ok(AdapterState::PoweredOn),
        _ => Err(format!("invalid argument: unknown adapter state '{s}'")),
    }
}

fn collect_allowed_services(opts: &RequestOptions) -> Result<Vec<String>, (&'static str, String)> {
    let mut allowed = Vec::new();
    for f in &opts.filters {
        for mf in &f.manufacturer_data {
            if is_manufacturer_data_blocklisted(mf.company_identifier, &mf.data_prefix, &mf.mask) {
                return Err((
                    "SecurityError",
                    "requestDevice() called with a filter containing a blocklisted UUID or manufacturer data. https://goo.gl/4NeimX".to_owned(),
                ));
            }
        }
        if let Some(ref svcs) = f.services {
            for s in svcs {
                if service_blocklist(s).is_some() {
                    return Err((
                        "SecurityError",
                        "requestDevice() called with a filter containing a blocklisted UUID or manufacturer data. https://goo.gl/4NeimX".to_owned(),
                    ));
                }
                if !allowed.contains(s) {
                    allowed.push(s.clone());
                }
            }
        }
    }
    for s in &opts.optional_services {
        if service_blocklist(s).is_none() && !allowed.contains(s) {
            allowed.push(s.clone());
        }
    }
    Ok(allowed)
}

impl ContextServices {
    /// A `BluetoothEmulation.<method>` CDP command.
    pub fn bluetooth_emulation_command(&self, method: &str, params: &Json) -> Result<Json, String> {
        let ext = state(self);
        let mut st = ext.borrow_mut();
        match method {
            "enableEvents" => {
                st.listening = true;
                Ok(json!({}))
            }
            "disableEvents" => {
                st.listening = false;
                st.events.clear();
                Ok(json!({}))
            }
            "simulateAdapter" => {
                let s = params["state"].as_str().ok_or("invalid argument: state is required")?;
                let parsed = parse_adapter_state(s)?;
                st.adapter = Some(parsed);
                Ok(json!({}))
            }
            "disableSimulation" => {
                let addrs: Vec<String> = st.peripherals.keys().cloned().collect();
                for addr in addrs {
                    st.disconnect_address(&addr);
                }
                st.adapter = None;
                st.peripherals.clear();
                st.granted.clear();
                st.reject_all_pending();
                st.broadcast(json!({ "kind": "disabled" }));
                Ok(json!({}))
            }
            "simulatePreconnectedPeripheral" => {
                let address = params["address"].as_str().ok_or("invalid argument: address is required")?.to_owned();
                let name = params["name"].as_str().map(str::to_owned);
                let mut mfg = Vec::new();
                if let Some(arr) = params["manufacturerData"].as_array() {
                    for entry in arr {
                        let key = entry["key"].as_u64().ok_or("invalid argument: manufacturerData.key")?;
                        if key > u16::MAX as u64 {
                            return Err("invalid argument: manufacturerData.key out of range".to_owned());
                        }
                        let b64 = entry["data"].as_str().ok_or("invalid argument: manufacturerData.data")?;
                        let bytes = base64::engine::general_purpose::STANDARD
                            .decode(b64)
                            .map_err(|_| "invalid argument: manufacturerData.data is not valid base64".to_owned())?;
                        mfg.push((key as u16, bytes));
                    }
                }
                let mut known = Vec::new();
                if let Some(arr) = params["knownServiceUuids"].as_array() {
                    for item in arr {
                        let u = item.as_str().ok_or("invalid argument: knownServiceUuids item must be string")?;
                        known.push(u.to_ascii_lowercase());
                    }
                }
                let id = st.find_or_id(&address);
                if let Some(existing) = st.peripherals.get_mut(&address) {
                    existing.name = name;
                    existing.manufacturer_data = mfg;
                    existing.known_service_uuids = known;
                } else {
                    st.peripherals.insert(
                        address.clone(),
                        SimPeripheral {
                            id,
                            address,
                            name,
                            manufacturer_data: mfg,
                            known_service_uuids: known,
                            connected: false,
                            has_bearer: false,
                            conn_gen: 0,
                            services: Vec::new(),
                        },
                    );
                }
                Ok(json!({}))
            }
            "handleRequestDevicePrompt" => {
                let prompt_id = params["prompt"].as_str().ok_or("invalid argument: prompt is required")?;
                let accept = params["accept"].as_bool().ok_or("invalid argument: accept is required")?;
                let pos = st
                    .pending_prompts
                    .iter()
                    .position(|p| p.prompt_id == prompt_id)
                    .ok_or_else(|| format!("invalid argument: unknown prompt '{prompt_id}'"))?;
                let pending = st.pending_prompts.remove(pos);
                if !accept {
                    st.post_to_page(
                        &pending.page,
                        json!({
                            "kind": "op",
                            "opId": pending.op_id,
                            "ok": false,
                            "name": "NotFoundError",
                            "message": "User cancelled the requestDevice() chooser."
                        }),
                    );
                    return Ok(json!({}));
                }
                let dev_id = params["device"].as_str().ok_or("invalid argument: device is required")?;
                let chosen = pending
                    .devices
                    .iter()
                    .find(|d| d.id == dev_id)
                    .cloned()
                    .ok_or_else(|| format!("invalid argument: unknown device '{dev_id}'"))?;
                let key = (pending.origin.clone(), chosen.address.clone());
                let (entry_id, entry_address, entry_name) = {
                    let entry = st.granted.entry(key).or_insert_with(|| GrantedDevice {
                        id: chosen.id.clone(),
                        address: chosen.address.clone(),
                        name: chosen.name.clone(),
                        allowed_services: Vec::new(),
                    });
                    entry.name = chosen.name.clone();
                    for s in &pending.allowed_services {
                        if !entry.allowed_services.contains(s) {
                            entry.allowed_services.push(s.clone());
                        }
                    }
                    (entry.id.clone(), entry.address.clone(), entry.name.clone())
                };
                let conn_gen = st.peripherals.get(&chosen.address).map_or(0, |p| p.conn_gen);
                let connected = st.peripherals.get(&chosen.address).is_some_and(|p| p.connected);
                let result = json!({
                    "id": entry_id,
                    "address": entry_address,
                    "name": entry_name,
                    "connected": connected,
                    "connGen": conn_gen,
                });
                st.post_to_page(
                    &pending.page,
                    json!({ "kind": "op", "opId": pending.op_id, "ok": true, "value": result }),
                );
                Ok(json!({}))
            }
            "simulateGattConnectionResponse" => {
                let address = params["address"].as_str().ok_or("invalid argument: address is required")?;
                let code = params["code"].as_i64().ok_or("invalid argument: code is required")?;
                if !st.peripherals.contains_key(address) {
                    return Err(format!("invalid argument: unknown peripheral '{address}'"));
                }
                if let Some(pos) = st.pending_connections.iter().position(|c| c.address == address) {
                    let pending = st.pending_connections.remove(pos);
                    if code == 0 {
                        let gen = if let Some(p) = st.peripherals.get_mut(address) {
                            p.connected = true;
                            p.has_bearer = true;
                            p.conn_gen
                        } else {
                            0
                        };
                        st.post_to_page(
                            &pending.page,
                            json!({ "kind": "op", "opId": pending.op_id, "ok": true, "value": { "connGen": gen } }),
                        );
                    } else {
                        if let Some(p) = st.peripherals.get_mut(address) {
                            p.connected = false;
                            p.has_bearer = false;
                        }
                        st.post_to_page(
                            &pending.page,
                            json!({
                                "kind": "op",
                                "opId": pending.op_id,
                                "ok": false,
                                "name": "NetworkError",
                                "message": format!("Connection failed (HCI error 0x{code:02x}).")
                            }),
                        );
                    }
                }
                Ok(json!({}))
            }
            "simulateGattDisconnection" => {
                let address = params["address"].as_str().ok_or("invalid argument: address is required")?;
                if !st.peripherals.contains_key(address) {
                    return Err(format!("invalid argument: unknown peripheral '{address}'"));
                }
                st.disconnect_address(address);
                Ok(json!({}))
            }
            "simulateService" => {
                let address = params["address"].as_str().ok_or("invalid argument: address is required")?;
                let uuid = params["uuid"].as_str().ok_or("invalid argument: uuid is required")?.to_ascii_lowercase();
                let ty = params["type"].as_str().ok_or("invalid argument: type is required")?;
                let p = st
                    .peripherals
                    .get_mut(address)
                    .ok_or_else(|| format!("invalid argument: unknown peripheral '{address}'"))?;
                match ty {
                    "add" => {
                        if let Some(existing) = p.services.iter_mut().find(|s| s.uuid == uuid) {
                            existing.removed = false;
                        } else {
                            p.services.push(SimService { uuid, characteristics: Vec::new(), removed: false });
                        }
                    }
                    "remove" => {
                        if let Some(existing) = p.services.iter_mut().find(|s| s.uuid == uuid && !s.removed) {
                            existing.removed = true;
                            for c in &mut existing.characteristics {
                                c.removed = true;
                                for d in &mut c.descriptors {
                                    d.removed = true;
                                }
                            }
                        } else {
                            return Err(format!("invalid argument: unknown service '{uuid}'"));
                        }
                    }
                    _ => return Err(format!("invalid argument: unknown service simulation type '{ty}'")),
                }
                Ok(json!({}))
            }
            "simulateCharacteristic" => {
                let address = params["address"].as_str().ok_or("invalid argument: address is required")?;
                let service_uuid = params["serviceUuid"].as_str().ok_or("invalid argument: serviceUuid is required")?.to_ascii_lowercase();
                let char_uuid = params["characteristicUuid"]
                    .as_str()
                    .ok_or("invalid argument: characteristicUuid is required")?
                    .to_ascii_lowercase();
                let ty = params["type"].as_str().ok_or("invalid argument: type is required")?;
                let p = st
                    .peripherals
                    .get_mut(address)
                    .ok_or_else(|| format!("invalid argument: unknown peripheral '{address}'"))?;
                let svc = p
                    .services
                    .iter_mut()
                    .find(|s| s.uuid == service_uuid && !s.removed)
                    .ok_or_else(|| format!("invalid argument: unknown service '{service_uuid}'"))?;
                match ty {
                    "add" => {
                        let props = if params["characteristicProperties"].is_object() {
                            CharacteristicProps::from_json(&params["characteristicProperties"])?
                        } else {
                            CharacteristicProps::default()
                        };
                        if let Some(existing) = svc.characteristics.iter_mut().find(|c| c.uuid == char_uuid) {
                            existing.removed = false;
                            existing.properties = props;
                        } else {
                            svc.characteristics.push(SimCharacteristic {
                                uuid: char_uuid,
                                properties: props,
                                descriptors: Vec::new(),
                                removed: false,
                            });
                        }
                    }
                    "remove" => {
                        if let Some(existing) = svc.characteristics.iter_mut().find(|c| c.uuid == char_uuid && !c.removed) {
                            existing.removed = true;
                            for d in &mut existing.descriptors {
                                d.removed = true;
                            }
                        } else {
                            return Err(format!("invalid argument: unknown characteristic '{char_uuid}'"));
                        }
                    }
                    _ => return Err(format!("invalid argument: unknown characteristic simulation type '{ty}'")),
                }
                Ok(json!({}))
            }
            "simulateCharacteristicResponse" => {
                let address = params["address"].as_str().ok_or("invalid argument: address is required")?;
                let service_uuid = params["serviceUuid"].as_str().ok_or("invalid argument: serviceUuid is required")?.to_ascii_lowercase();
                let char_uuid = params["characteristicUuid"]
                    .as_str()
                    .ok_or("invalid argument: characteristicUuid is required")?
                    .to_ascii_lowercase();
                let ty = params["type"].as_str().ok_or("invalid argument: type is required")?;
                let code = params["code"].as_i64().ok_or("invalid argument: code is required")?;
                let data: Option<Vec<u8>> = if let Some(arr) = params["data"].as_array() {
                    let mut out = Vec::with_capacity(arr.len());
                    for v in arr {
                        let n = v.as_u64().ok_or("invalid argument: data bytes must be integers")?;
                        if n > 255 {
                            return Err("invalid argument: data byte out of range".to_owned());
                        }
                        out.push(n as u8);
                    }
                    Some(out)
                } else {
                    None
                };
                if let Some(pos) = st.pending_char_ops.iter().position(|op| {
                    op.address == address
                        && op.service_uuid == service_uuid
                        && op.characteristic_uuid == char_uuid
                        && (op.op_type == ty || (ty == "write" && op.op_type == "write-with-response"))
                }) {
                    let pending = st.pending_char_ops.remove(pos);
                    if code == 0 {
                        st.post_to_page(
                            &pending.page,
                            json!({ "kind": "op", "opId": pending.op_id, "ok": true, "value": { "data": data.unwrap_or_default() } }),
                        );
                    } else {
                        let (name, message) = gatt_error_name_and_message(code);
                        st.post_to_page(
                            &pending.page,
                            json!({ "kind": "op", "opId": pending.op_id, "ok": false, "name": name, "message": message }),
                        );
                    }
                }
                Ok(json!({}))
            }
            "simulateDescriptor" => {
                let address = params["address"].as_str().ok_or("invalid argument: address is required")?;
                let service_uuid = params["serviceUuid"].as_str().ok_or("invalid argument: serviceUuid is required")?.to_ascii_lowercase();
                let char_uuid = params["characteristicUuid"]
                    .as_str()
                    .ok_or("invalid argument: characteristicUuid is required")?
                    .to_ascii_lowercase();
                let desc_uuid = params["descriptorUuid"]
                    .as_str()
                    .ok_or("invalid argument: descriptorUuid is required")?
                    .to_ascii_lowercase();
                let ty = params["type"].as_str().ok_or("invalid argument: type is required")?;
                let p = st
                    .peripherals
                    .get_mut(address)
                    .ok_or_else(|| format!("invalid argument: unknown peripheral '{address}'"))?;
                let svc = p
                    .services
                    .iter_mut()
                    .find(|s| s.uuid == service_uuid && !s.removed)
                    .ok_or_else(|| format!("invalid argument: unknown service '{service_uuid}'"))?;
                let ch = svc
                    .characteristics
                    .iter_mut()
                    .find(|c| c.uuid == char_uuid && !c.removed)
                    .ok_or_else(|| format!("invalid argument: unknown characteristic '{char_uuid}'"))?;
                match ty {
                    "add" => {
                        if let Some(existing) = ch.descriptors.iter_mut().find(|d| d.uuid == desc_uuid) {
                            existing.removed = false;
                        } else {
                            ch.descriptors.push(SimDescriptor { uuid: desc_uuid, removed: false });
                        }
                    }
                    "remove" => {
                        if let Some(existing) = ch.descriptors.iter_mut().find(|d| d.uuid == desc_uuid && !d.removed) {
                            existing.removed = true;
                        } else {
                            return Err(format!("invalid argument: unknown descriptor '{desc_uuid}'"));
                        }
                    }
                    _ => return Err(format!("invalid argument: unknown descriptor simulation type '{ty}'")),
                }
                Ok(json!({}))
            }
            "simulateDescriptorResponse" => {
                let address = params["address"].as_str().ok_or("invalid argument: address is required")?;
                let service_uuid = params["serviceUuid"].as_str().ok_or("invalid argument: serviceUuid is required")?.to_ascii_lowercase();
                let char_uuid = params["characteristicUuid"]
                    .as_str()
                    .ok_or("invalid argument: characteristicUuid is required")?
                    .to_ascii_lowercase();
                let desc_uuid = params["descriptorUuid"]
                    .as_str()
                    .ok_or("invalid argument: descriptorUuid is required")?
                    .to_ascii_lowercase();
                let ty = params["type"].as_str().ok_or("invalid argument: type is required")?;
                let code = params["code"].as_i64().ok_or("invalid argument: code is required")?;
                let data: Option<Vec<u8>> = if let Some(arr) = params["data"].as_array() {
                    let mut out = Vec::with_capacity(arr.len());
                    for v in arr {
                        let n = v.as_u64().ok_or("invalid argument: data bytes must be integers")?;
                        if n > 255 {
                            return Err("invalid argument: data byte out of range".to_owned());
                        }
                        out.push(n as u8);
                    }
                    Some(out)
                } else {
                    None
                };
                if let Some(pos) = st.pending_desc_ops.iter().position(|op| {
                    op.address == address
                        && op.service_uuid == service_uuid
                        && op.characteristic_uuid == char_uuid
                        && op.descriptor_uuid == desc_uuid
                        && (op.op_type == ty || (ty == "write" && op.op_type == "write-with-response"))
                }) {
                    let pending = st.pending_desc_ops.remove(pos);
                    if code == 0 {
                        st.post_to_page(
                            &pending.page,
                            json!({ "kind": "op", "opId": pending.op_id, "ok": true, "value": { "data": data.unwrap_or_default() } }),
                        );
                    } else {
                        let (name, message) = gatt_error_name_and_message(code);
                        st.post_to_page(
                            &pending.page,
                            json!({ "kind": "op", "opId": pending.op_id, "ok": false, "name": name, "message": message }),
                        );
                    }
                }
                Ok(json!({}))
            }
            _ => Err(format!("Unknown BluetoothEmulation method '{method}'")),
        }
    }

    /// Pending `BluetoothEmulation.*` events raised since the last call.
    pub fn take_bluetooth_emulation_events(&self) -> Vec<(&'static str, Json)> {
        std::mem::take(&mut state(self).borrow_mut().events)
    }
}

pub(crate) fn register_listener(page: &Rc<PageDom>, realm: WeakRealm, callback: Persistent) {
    let ext = state(&page.context_services());
    let mut st = ext.borrow_mut();
    st.listeners.retain(|l| l.page.strong_count() > 0 && l.realm.upgrade().is_some());
    st.listeners.push(RealmListener { page_id: page.id(), page: Rc::downgrade(page), realm, callback });
}

pub(crate) fn get_availability(page: &PageDom) -> bool {
    let ext = state(&page.context_services());
    let st = ext.borrow();
    matches!(st.adapter, Some(AdapterState::PoweredOff | AdapterState::PoweredOn))
}

pub(crate) fn get_devices(page: &PageDom) -> Json {
    let origin = page.origin_key();
    let ext = state(&page.context_services());
    let st = ext.borrow();
    let list: Vec<Json> = st
        .granted
        .iter()
        .filter(|((orig, _), _)| orig == &origin)
        .map(|((_, addr), dev)| {
            let (connected, conn_gen) = st.peripherals.get(addr).map_or((false, 0), |p| (p.connected, p.conn_gen));
            json!({
                "id": dev.id,
                "address": dev.address,
                "name": dev.name,
                "connected": connected,
                "connGen": conn_gen,
            })
        })
        .collect();
    Json::Array(list)
}

pub(crate) fn forget_device(page: &PageDom, address: &str) {
    let origin = page.origin_key();
    let ext = state(&page.context_services());
    let mut st = ext.borrow_mut();
    st.granted.remove(&(origin, address.to_owned()));
}

pub(crate) fn request_device(page: &Rc<PageDom>, options_json: &str, op_id: u64) -> Result<(), (&'static str, String)> {
    let opts = parse_request_options(options_json)
        .map_err(|e| ("TypeError", format!("Failed to execute 'requestDevice' on 'Bluetooth': {e}")))?;
    let allowed_services = collect_allowed_services(&opts)?;

    let ext = state(&page.context_services());
    let mut st = ext.borrow_mut();
    if st.adapter != Some(AdapterState::PoweredOn) {
        return Err(("NotFoundError", "Bluetooth adapter not available.".to_owned()));
    }
    if !st.listening {
        return Err(("NotFoundError", "User cancelled the requestDevice() chooser.".to_owned()));
    }

    let mut devices: Vec<PromptDevice> = Vec::new();
    for p in st.peripherals.values() {
        let matched = if opts.accept_all_devices {
            true
        } else {
            let inc = opts.filters.iter().any(|f| matches_filter(p, f));
            let exc = opts.exclusion_filters.iter().any(|f| matches_filter(p, f));
            inc && !exc
        };
        if matched {
            devices.push(PromptDevice { id: p.id.clone(), address: p.address.clone(), name: p.name.clone() });
        }
    }
    devices.sort_by(|a, b| a.id.cmp(&b.id));

    let prompt_id = format!("pmt-{}", st.next_seq());
    let event_devices: Vec<Json> = devices
        .iter()
        .map(|d| json!({ "id": d.id, "name": d.name }))
        .collect();
    st.pending_prompts.push(PendingPrompt {
        prompt_id: prompt_id.clone(),
        op_id,
        page: Rc::downgrade(page),
        origin: page.origin_key(),
        devices,
        allowed_services,
    });
    st.emit(
        "requestDevicePromptUpdated",
        json!({ "pageId": page.id(), "prompt": prompt_id, "devices": event_devices }),
    );
    Ok(())
}

pub(crate) fn gatt_connect(page: &Rc<PageDom>, address: &str, op_id: u64) -> Result<Option<u64>, (&'static str, String)> {
    let origin = page.origin_key();
    let ext = state(&page.context_services());
    let mut st = ext.borrow_mut();
    if !st.granted.contains_key(&(origin, address.to_owned())) {
        return Err(("SecurityError", "Bluetooth device is no longer permitted; it was forgotten.".to_owned()));
    }
    let Some(p) = st.peripherals.get_mut(address) else {
        return Err(("NetworkError", "Bluetooth Device is no longer in range.".to_owned()));
    };
    if p.connected || p.has_bearer {
        p.connected = true;
        return Ok(Some(p.conn_gen));
    }
    st.pending_connections.push(PendingConnection { op_id, page: Rc::downgrade(page), address: address.to_owned() });
    st.emit("gattConnectionAttempted", json!({ "pageId": page.id(), "address": address }));
    Ok(None)
}

pub(crate) fn gatt_disconnect(page: &PageDom, address: &str) {
    let ext = state(&page.context_services());
    let mut st = ext.borrow_mut();
    let was_connected = if let Some(p) = st.peripherals.get_mut(address) {
        let prev = p.connected;
        p.connected = false;
        p.conn_gen += 1;
        prev
    } else {
        false
    };
    st.reject_pending_for_address(address);
    if was_connected {
        let gen = st.peripherals.get(address).map_or(0, |p| p.conn_gen);
        st.broadcast(json!({ "kind": "disconnected", "address": address, "connGen": gen }));
    }
}

pub(crate) fn conn_status(page: &PageDom, address: &str) -> (bool, u64) {
    let ext = state(&page.context_services());
    let st = ext.borrow();
    st.peripherals.get(address).map_or((false, 0), |p| (p.connected, p.conn_gen))
}

pub(crate) fn get_primary_services(
    page: &PageDom,
    address: &str,
    expected_conn_gen: u64,
    uuid_opt: Option<&str>,
) -> Result<Vec<String>, (&'static str, String)> {
    let origin = page.origin_key();
    let ext = state(&page.context_services());
    let st = ext.borrow();
    let Some(granted) = st.granted.get(&(origin, address.to_owned())) else {
        return Err(("SecurityError", "Origin is not allowed to access this device.".to_owned()));
    };
    let Some(p) = st.peripherals.get(address) else {
        return Err(("NetworkError", "GATT Server is disconnected. Cannot retrieve services. (Re)connect first with `device.gatt.connect`.".to_owned()));
    };
    if !p.connected || p.conn_gen != expected_conn_gen {
        return Err(("NetworkError", "GATT Server is disconnected. Cannot retrieve services. (Re)connect first with `device.gatt.connect`.".to_owned()));
    }
    if let Some(uuid) = uuid_opt {
        if !granted.allowed_services.iter().any(|u| u == uuid) || service_blocklist(uuid).is_some() {
            return Err((
                "SecurityError",
                "Origin is not allowed to access the service. Tip: Add the service UUID to 'optionalServices' in requestDevice() options. https://goo.gl/HxfxSQ".to_owned(),
            ));
        }
        let found: Vec<String> = p.services.iter().filter(|s| !s.removed && s.uuid == uuid).map(|s| s.uuid.clone()).collect();
        if found.is_empty() {
            return Err(("NotFoundError", format!("No Services matching UUID {uuid} found in Device.")));
        }
        Ok(found)
    } else {
        if granted.allowed_services.is_empty() {
            return Err((
                "SecurityError",
                "Origin is not allowed to access any service. Tip: Add the service UUID to 'optionalServices' in requestDevice() options. https://goo.gl/HxfxSQ".to_owned(),
            ));
        }
        let found: Vec<String> = p
            .services
            .iter()
            .filter(|s| !s.removed && granted.allowed_services.contains(&s.uuid) && service_blocklist(&s.uuid).is_none())
            .map(|s| s.uuid.clone())
            .collect();
        if found.is_empty() {
            return Err(("NotFoundError", "No Services found in device.".to_owned()));
        }
        Ok(found)
    }
}

fn check_service<'a>(
    st: &'a BluetoothState,
    address: &str,
    conn_gen: u64,
    service_uuid: &str,
    what: &str,
) -> Result<&'a SimService, (&'static str, String)> {
    let Some(p) = st.peripherals.get(address) else {
        return Err(("NetworkError", format!("GATT Server is disconnected. Cannot retrieve {what}. (Re)connect first with `device.gatt.connect`.")));
    };
    if !p.connected {
        return Err(("NetworkError", format!("GATT Server is disconnected. Cannot retrieve {what}. (Re)connect first with `device.gatt.connect`.")));
    }
    if p.conn_gen != conn_gen {
        return Err(("InvalidStateError", format!("Service with UUID {service_uuid} is no longer valid. Remember to retrieve the service again after reconnecting.")));
    }
    let Some(svc) = p.services.iter().find(|s| s.uuid == service_uuid) else {
        return Err(("InvalidStateError", "GATT Service no longer exists.".to_owned()));
    };
    if svc.removed {
        return Err(("InvalidStateError", "GATT Service no longer exists.".to_owned()));
    }
    Ok(svc)
}

pub(crate) fn get_characteristics(
    page: &PageDom,
    address: &str,
    conn_gen: u64,
    service_uuid: &str,
    uuid_opt: Option<&str>,
) -> Result<Json, (&'static str, String)> {
    let ext = state(&page.context_services());
    let st = ext.borrow();
    let svc = check_service(&st, address, conn_gen, service_uuid, "characteristics")?;
    if let Some(uuid) = uuid_opt {
        if matches!(characteristic_blocklist(uuid), Some(BlocklistRule::Exclude)) {
            return Err(("SecurityError", "getCharacteristic(s) called with blocklisted UUID. https://goo.gl/4NeimX".to_owned()));
        }
        let matches: Vec<Json> = svc
            .characteristics
            .iter()
            .filter(|c| !c.removed && c.uuid == uuid)
            .map(|c| json!({ "uuid": c.uuid, "properties": c.properties.to_json() }))
            .collect();
        if matches.is_empty() {
            return Err(("NotFoundError", format!("No Characteristics matching UUID {uuid} found in Service with UUID {service_uuid}.")));
        }
        Ok(Json::Array(matches))
    } else {
        let matches: Vec<Json> = svc
            .characteristics
            .iter()
            .filter(|c| !c.removed && !matches!(characteristic_blocklist(&c.uuid), Some(BlocklistRule::Exclude)))
            .map(|c| json!({ "uuid": c.uuid, "properties": c.properties.to_json() }))
            .collect();
        if matches.is_empty() {
            return Err(("NotFoundError", "No Characteristics found in service.".to_owned()));
        }
        Ok(Json::Array(matches))
    }
}

pub(crate) fn get_descriptors(
    page: &PageDom,
    address: &str,
    conn_gen: u64,
    service_uuid: &str,
    char_uuid: &str,
    uuid_opt: Option<&str>,
) -> Result<Vec<String>, (&'static str, String)> {
    let ext = state(&page.context_services());
    let st = ext.borrow();
    let svc = check_service(&st, address, conn_gen, service_uuid, "descriptors")?;
    let ch = svc
        .characteristics
        .iter()
        .find(|c| c.uuid == char_uuid && !c.removed)
        .ok_or_else(|| ("InvalidStateError", "GATT Characteristic no longer exists.".to_owned()))?;
    if let Some(uuid) = uuid_opt {
        if matches!(descriptor_blocklist(uuid), Some(BlocklistRule::Exclude)) {
            return Err(("SecurityError", "getDescriptor(s) called with blocklisted UUID. https://goo.gl/4NeimX".to_owned()));
        }
        let matches: Vec<String> = ch.descriptors.iter().filter(|d| !d.removed && d.uuid == uuid).map(|d| d.uuid.clone()).collect();
        if matches.is_empty() {
            return Err(("NotFoundError", format!("No Descriptors matching UUID {uuid} found in Characteristic with UUID {char_uuid}.")));
        }
        Ok(matches)
    } else {
        let matches: Vec<String> = ch
            .descriptors
            .iter()
            .filter(|d| !d.removed && !matches!(descriptor_blocklist(&d.uuid), Some(BlocklistRule::Exclude)))
            .map(|d| d.uuid.clone())
            .collect();
        if matches.is_empty() {
            return Err(("NotFoundError", "No Descriptors found in characteristic.".to_owned()));
        }
        Ok(matches)
    }
}

pub(crate) fn start_char_op(
    page: &Rc<PageDom>,
    address: &str,
    conn_gen: u64,
    service_uuid: &str,
    char_uuid: &str,
    op_type: &str,
    data: Option<Vec<u8>>,
    op_id: u64,
) -> Result<bool, (&'static str, String)> {
    let ext = state(&page.context_services());
    let mut st = ext.borrow_mut();
    let effective_op = {
        let svc = check_service(&st, address, conn_gen, service_uuid, "characteristic value")?;
        let ch = svc
            .characteristics
            .iter()
            .find(|c| c.uuid == char_uuid && !c.removed)
            .ok_or_else(|| ("InvalidStateError", "GATT Characteristic no longer exists.".to_owned()))?;
        let effective = match op_type {
            "write" => {
                if ch.properties.write {
                    "write-with-response"
                } else if ch.properties.write_without_response {
                    "write-without-response"
                } else {
                    return Err(("NotSupportedError", "GATT operation not permitted.".to_owned()));
                }
            }
            other => other,
        };
        let rule = characteristic_blocklist(char_uuid);
        let is_read = effective == "read";
        let is_write = effective == "write-with-response" || effective == "write-without-response";
        if (is_read && matches!(rule, Some(BlocklistRule::ExcludeReads | BlocklistRule::Exclude)))
            || (is_write && matches!(rule, Some(BlocklistRule::ExcludeWrites | BlocklistRule::Exclude)))
        {
            return Err(("SecurityError", "GATT operation blocked by blocklist. https://goo.gl/4NeimX".to_owned()));
        }
        let supported = match effective {
            "read" => ch.properties.read,
            "write-with-response" => ch.properties.write,
            "write-without-response" => ch.properties.write_without_response,
            "subscribe-to-notifications" | "unsubscribe-from-notifications" => ch.properties.notify || ch.properties.indicate,
            _ => false,
        };
        if !supported {
            return Err(("NotSupportedError", "GATT operation not permitted.".to_owned()));
        }
        effective.to_owned()
    };
    let needs_response = effective_op != "write-without-response";
    if needs_response {
        st.pending_char_ops.push(PendingCharOp {
            op_id,
            page: Rc::downgrade(page),
            address: address.to_owned(),
            service_uuid: service_uuid.to_owned(),
            characteristic_uuid: char_uuid.to_owned(),
            op_type: effective_op.clone(),
        });
    }
    let mut ev = json!({
        "pageId": page.id(),
        "address": address,
        "serviceUuid": service_uuid,
        "characteristicUuid": char_uuid,
        "type": effective_op,
    });
    if let Some(bytes) = data {
        ev["data"] = Json::Array(bytes.into_iter().map(Json::from).collect());
    }
    st.emit("characteristicEventGenerated", ev);
    Ok(needs_response)
}

pub(crate) fn start_desc_op(
    page: &Rc<PageDom>,
    address: &str,
    conn_gen: u64,
    service_uuid: &str,
    char_uuid: &str,
    desc_uuid: &str,
    op_type: &str,
    data: Option<Vec<u8>>,
    op_id: u64,
) -> Result<(), (&'static str, String)> {
    let ext = state(&page.context_services());
    let mut st = ext.borrow_mut();
    {
        let svc = check_service(&st, address, conn_gen, service_uuid, "descriptor value")?;
        let ch = svc
            .characteristics
            .iter()
            .find(|c| c.uuid == char_uuid && !c.removed)
            .ok_or_else(|| ("InvalidStateError", "GATT Characteristic no longer exists.".to_owned()))?;
        let _d = ch
            .descriptors
            .iter()
            .find(|d| d.uuid == desc_uuid && !d.removed)
            .ok_or_else(|| ("InvalidStateError", "GATT Descriptor no longer exists.".to_owned()))?;
        let rule = descriptor_blocklist(desc_uuid);
        if (op_type == "read" && matches!(rule, Some(BlocklistRule::ExcludeReads | BlocklistRule::Exclude)))
            || (op_type != "read" && matches!(rule, Some(BlocklistRule::ExcludeWrites | BlocklistRule::Exclude)))
        {
            return Err(("SecurityError", "GATT operation blocked by blocklist. https://goo.gl/4NeimX".to_owned()));
        }
    }
    st.pending_desc_ops.push(PendingDescOp {
        op_id,
        page: Rc::downgrade(page),
        address: address.to_owned(),
        service_uuid: service_uuid.to_owned(),
        characteristic_uuid: char_uuid.to_owned(),
        descriptor_uuid: desc_uuid.to_owned(),
        op_type: op_type.to_owned(),
    });
    let mut ev = json!({
        "pageId": page.id(),
        "address": address,
        "serviceUuid": service_uuid,
        "characteristicUuid": char_uuid,
        "descriptorUuid": desc_uuid,
        "type": op_type,
    });
    if let Some(bytes) = data {
        ev["data"] = Json::Array(bytes.into_iter().map(Json::from).collect());
    }
    st.emit("descriptorEventGenerated", ev);
    Ok(())
}
