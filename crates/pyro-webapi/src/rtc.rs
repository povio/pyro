//! WebRTC signaling (`RTCPeerConnection`, `RTCSessionDescription`, `RTCRtpTransceiver`, ...), made in JS
//! (rtc_peer_connection.js) on a realm's first use. The module is the JSEP layer only: it has no network
//! transport (no ICE agent, DTLS or SCTP), so a connection never becomes `connected`. What it needs from
//! the engine is small: the P-256 key and ECDSA signature of a self-signed certificate (the page may be an
//! insecure context without `crypto.subtle`, and `generateCertificate()` works there), SHA-256 for the
//! certificate fingerprint, and the media stream module (remote tracks are `MediaStreamTrack`s of it).
//! Binary values cross as lowercase hex strings.

use p256::ecdsa::signature::hazmat::PrehashSigner;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use p256::SecretKey;
use pyro_js::{ClassDef, JsClass, JsError, JsResult, Object, Scope, Value};
use sha2::{Digest, Sha256};

use crate::lazy_module::{lazy_globals, LazyModule};
use crate::window::WindowHost;

pub(crate) static MODULE: LazyModule = LazyModule {
    key: "lpRtcPeerConnection",
    source: include_str!("rtc_peer_connection.js"),
    url: "pyro://internal/rtc_peer_connection.js",
    natives: Some(natives),
};

pub(crate) fn define_globals<W: JsClass>(def: &mut ClassDef<W>)
where
    W::Data: WindowHost,
{
    lazy_globals!(
        def,
        MODULE,
        "RTCPeerConnection",
        "RTCSessionDescription",
        "RTCIceCandidate",
        "RTCIceCandidatePair",
        "RTCRtpSender",
        "RTCRtpReceiver",
        "RTCRtpTransceiver",
        "RTCDtlsTransport",
        "RTCIceTransport",
        "RTCSctpTransport",
        "RTCDataChannel",
        "RTCDataChannelEvent",
        "RTCTrackEvent",
        "RTCPeerConnectionIceEvent",
        "RTCPeerConnectionIceErrorEvent",
        "RTCError",
        "RTCErrorEvent",
        "RTCCertificate",
        "RTCDTMFSender",
        "RTCDTMFToneChangeEvent",
        "MediaStreamEvent",
        "RTCStatsReport",
        "RTCEncodedVideoFrame",
        "RTCEncodedAudioFrame",
        "RTCRtpScriptTransform",
        "RTCIdentityAssertion",
    );
}

fn from_hex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).filter_map(|i| s.get(2 * i..2 * i + 2).and_then(|h| u8::from_str_radix(h, 16).ok())).collect()
}

fn to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let native = s.object();
    // The realm's pristine FinalizationRegistry, captured with its intrinsics (lib.rs `install`): the module is made
    // after page script ran, and the registry's callback frees a connection slot.
    let primitives = s.kept_value("rtc primitives").ok_or_else(|| JsError::type_error("WebRTC is not available in this realm"))?;
    native.set_atom("primitives", primitives)?;
    native.set_atom("noteRtc", s.function("noteRtc", |s, _this, a| {
        if let Ok(page) = crate::target::page_of(s) {
            let delta = a.get(0).to_number().unwrap_or(1.0) as isize;
            page.note_rtc_open(delta);
        }
        Ok(s.undefined())
    })?.value())?;
    // The certificates' private keys are native key material (crypto_subtle.rs KeyHandle), never text: this script
    // is made after page script ran, and a hex string of the scalar went through `split` and `parseInt` it could
    // have replaced.
    // p256Generate(): [private key material, "<uncompressed public point hex>"].
    let generate = s.function("p256Generate", |s, _, _| {
        let key = SecretKey::random(&mut rand_core::OsRng);
        let public = key.public_key().to_encoded_point(false);
        let secret = key.to_bytes();
        Ok(s.array(&[crate::crypto_subtle::key_handle(s, secret.to_vec())?, s.string(&to_hex(public.as_bytes()))])?.value())
    })?;
    native.set_atom("p256Generate", generate.value())?;
    // p256Sign(private key material, messageHex): ECDSA over SHA-256, as r || s (64 bytes) in hex.
    let sign = s.function("p256Sign", |s, _, a| {
        let operation = |m: &str| JsError::dom("OperationError", m.to_string());
        let secret = SecretKey::from_slice(&crate::crypto_subtle::clone_bytes(s, a.get(0))?).map_err(|_| operation("Invalid EC private key"))?;
        let signing = SigningKey::from_bytes(&secret.to_bytes()).map_err(|_| operation("Invalid EC private key"))?;
        let digest = Sha256::digest(from_hex(&a.get(1).to_string()?));
        let signature: Signature = signing
            .sign_prehash(digest.as_slice())
            .map_err(|e: p256::ecdsa::Error| JsError::dom("OperationError", e.to_string()))?;
        Ok(s.string(&to_hex(signature.to_bytes().as_slice())))
    })?;
    native.set_atom("p256Sign", sign.value())?;
    // sha256(messageHex) -> digest hex (the certificate fingerprint).
    let sha = s.function("sha256", |s, _, a| {
        let digest = Sha256::digest(from_hex(&a.get(0).to_string()?));
        Ok(s.string(&to_hex(digest.as_slice())))
    })?;
    native.set_atom("sha256", sha.value())?;
    // rsaGenerate(bits): [PKCS #8 key material, "<spki hex>"] of a new RSA key (the exponent is 65537).
    let rsa_generate = s.function("rsaGenerate", |s, _, a| {
        let bits = a.get(0).to_number()? as u32;
        let (private, public) = crate::crypto_subtle::rsa_certificate_key(bits)?;
        Ok(s.array(&[crate::crypto_subtle::key_handle(s, private)?, s.string(&to_hex(&public))])?.value())
    })?;
    native.set_atom("rsaGenerate", rsa_generate.value())?;
    // rsaSign(PKCS #8 key material, messageHex): RSASSA-PKCS1-v1_5 / SHA-256 signature in hex.
    let rsa_sign = s.function("rsaSign", |s, _, a| {
        let signature = crate::crypto_subtle::rsa_certificate_sign(&crate::crypto_subtle::clone_bytes(s, a.get(0))?, &from_hex(&a.get(1).to_string()?))?;
        Ok(s.string(&to_hex(&signature)))
    })?;
    native.set_atom("rsaSign", rsa_sign.value())?;
    // random(n): n random bytes from the OS CSPRNG as hex (credentials, ids), n at most 1024.
    let random = s.function("random", |s, _, a| {
        let n = (a.get(0).to_number()? as usize).min(1024);
        let mut bytes = vec![0u8; n];
        getrandom::fill(&mut bytes).map_err(|e| JsError::dom("OperationError", format!("random source failed: {e}")))?;
        Ok(s.string(&to_hex(&bytes)))
    })?;
    native.set_atom("random", random.value())?;
    // mediaStream(): this realm's media stream module (media_stream.js): remote tracks and streams are its.
    let media = s.function("mediaStream", |s, _, _| {
        let page = crate::target::page_of(s)?;
        Ok(crate::media_stream::MODULE.module(s, &page)?.value())
    })?;
    native.set_atom("mediaStream", media.value())?;
    let allowlist = s.function("checkWebRtcAllowlist", |s, _, _| {
        let page = crate::target::page_of(s)?;
        if let Some(list) = crate::csp::policy_list(&page) {
            let outcome = list.check_webrtc();
            if !outcome.violations.is_empty() {
                let mut violations = outcome.violations;
                crate::csp::locate(&mut violations, crate::csp::SourceLocation::running(s).as_ref());
                crate::csp::report(&page, violations, None);
            }
            if outcome.blocked {
                return Ok(s.boolean(true));
            }
        }
        let Some(policy) = page.connection_allowlist() else {
            return Ok(s.boolean(false));
        };
        let (blocked, reports) = policy.check_webrtc();
        let doc_url = crate::csp_report::strip_url_for_report(&page.document_url());
        for report in reports {
            let mut body = serde_json::Map::new();
            body.insert("url".into(), doc_url.clone().into());
            body.insert("connection".into(), "webrtc".into());
            body.insert(
                "allowlist".into(),
                serde_json::Value::Array(report.allowlist.into_iter().map(serde_json::Value::String).collect()),
            );
            body.insert("disposition".into(), report.disposition.as_str().into());
            crate::reporting_store::queue_report_for_document(
                &page,
                crate::reporting_store::ReportInput {
                    report_type: "connection-allowlist",
                    url: doc_url.clone(),
                    body,
                    destination: report.report_to,
                },
            );
        }
        Ok(s.boolean(blocked))
    })?;
    native.set_atom("checkWebRtcAllowlist", allowlist.value())?;
    let post_rtc_transform = s.function("postRtcTransform", |s, _, a| {
        crate::worker::post_rtc_transform(s, a.get(0), a.get(1), a.get(2))?;
        Ok(s.undefined())
    })?;
    native.set_atom("postRtcTransform", post_rtc_transform.value())?;
    let sframe_bridge = s.function("sframeBridge", |s, _, a| {
        crate::sframe::transform_bridge(s, a.get(0), &a.get(1).to_string()?)
    })?;
    native.set_atom("sframeBridge", sframe_bridge.value())?;
    let origin = s.function("origin", |s, _, _| {
        let page = crate::target::page_of(s)?;
        Ok(s.string(&page.origin_key()))
    })?;
    native.set_atom("origin", origin.value())?;
    Ok(native)
}

/// Calls a helper on the active realm's RTC module (Window) or worker `__pyroDcBridge` (Worker).
/// Returns `Ok(None)` for read-only checks if the module/bridge is not loaded yet when `require_loaded` is false.
pub(crate) fn rtc_bridge_call<'s>(
    s: &Scope<'s>,
    name: &'static str,
    args: &[Value<'s>],
    require_loaded: bool,
) -> JsResult<Option<Value<'s>>> {
    if let Some(bridge) = s.global().get_atom("__pyroDcBridge")?.as_object() {
        let func = bridge.get_atom(name)?;
        if let Some(func) = func.as_object() {
            return func.call(Some(bridge), args).map(Some);
        }
        return Ok(None);
    }
    let page = crate::target::page_of(s)?;
    if require_loaded {
        return MODULE.helper(s, &page, name, args).map(Some);
    }
    let Some(module) = MODULE.existing(s, &page)? else {
        return Ok(None);
    };
    let Some(func) = module.get_atom(name)?.as_object() else {
        return Ok(None);
    };
    func.call(None, args).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trips() {
        let bytes = [0u8, 1, 0x7f, 0x80, 0xff];
        assert_eq!(to_hex(&bytes), "00017f80ff");
        assert_eq!(from_hex("00017f80ff"), bytes);
        // A trailing odd digit and non-hex pairs are dropped, not guessed.
        assert_eq!(from_hex("0a1"), vec![0x0a]);
        assert_eq!(from_hex("zz0a"), vec![0x0a]);
    }

    #[test]
    fn sha256_of_nothing_and_abc() {
        assert_eq!(to_hex(Sha256::digest([]).as_slice()), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(
            to_hex(Sha256::digest(from_hex("616263")).as_slice()),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
