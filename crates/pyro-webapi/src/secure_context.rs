//! `[SecureContext]` members added in JS modules (Web Locks, MediaDevices, Worklet): whether a window is a
//! secure context, and their removal from one that is not, so that `'locks' in navigator` and the
//! like are false there rather than present and undefined.

use pyro_js::{JsResult, Scope};

use crate::page::PageDom;

/// Interface objects on the global that exist only in a secure context.
const GLOBALS: &[&str] = &[
    "LockManager",
    "SubtleCrypto",
    "CryptoKey",
    "Lock",
    "MediaDevices", "MediaDeviceInfo", "InputDeviceInfo",
    "FontData", "queryLocalFonts",
    "DocumentPictureInPicture", "DocumentPictureInPictureEvent", "documentPictureInPicture",
    "MediaKeySystemAccess", "MediaKeys", "MediaKeySession", "MediaKeyStatusMap", "MediaKeyMessageEvent",
    "PaymentRequest", "PaymentResponse", "PaymentRequestUpdateEvent", "PaymentMethodChangeEvent", "MerchantValidationEvent",
    "Credential",
    "DigitalCredential",
    "CredentialsContainer",
    "PasswordCredential",
    "FederatedCredential",
    "OTPCredential",
    "PublicKeyCredential",
    "AuthenticatorResponse",
    "AuthenticatorAttestationResponse",
    "AuthenticatorAssertionResponse",
    "Worklet",
    "AudioWorklet",
    "ImageDecoder",
    "ImageTrackList",
    "ImageTrack",
    "AudioDecoder",
    "AudioEncoder",
    "VideoDecoder",
    "VideoEncoder",
    "cookieStore",
    "StorageBucketManager",
    "StorageBucket",
    "FileSystemHandle",
    "FileSystemDirectoryHandle",
    "FileSystemFileHandle",
    "FileSystemWritableFileStream",
    "FileSystemObserver",
    "showOpenFilePicker",
    "showSaveFilePicker",
    "showDirectoryPicker",
    "getScreenDetails",
    "minimize",
    "maximize",
    "restore",
    "setResizable",
    "subApps",
    "SubApps",
    "ScreenDetails",
    "ScreenDetailed",
    "Serial",
    "SerialPort",
    "HID",
    "HIDDevice",
    "HIDConnectionEvent",
    "HIDInputReportEvent",
    "NavigatorManagedData",
    "PushManager",
    "pushManager",
    "PushSubscription",
    "PushSubscriptionOptions",
    "PaymentManager",
    "LanguageModel",
    "LanguageDetector",
    "Summarizer",
    "Translator",
    "Writer",
    "Rewriter",
    "Proofreader",
    "DecisionModel",
    "SemanticEmbedder",
    "SpeechRecognition",
    "SpeechRecognitionErrorEvent",
    "SpeechRecognitionAlternative",
    "SpeechRecognitionResult",
    "SpeechRecognitionResultList",
    "SpeechRecognitionEvent",
    "SpeechRecognitionPhrase",
    "NDEFMessage", "NDEFRecord", "NDEFReader", "NDEFReadingEvent",
    "FaceDetector", "BarcodeDetector", "TextDetector",
    "AudioPlaybackStats",
    "FetchLaterResult",
    "ML",
    "MLContext",
    "MLGraph",
    "MLGraphBuilder",
    "MLOperand",
    "MLTensor",
    "PressureObserver",
    "PressureRecord",
    "Keyboard",
    "ClipboardItem",
    "Clipboard",
    "VirtualKeyboard",
    "Presentation", "PresentationRequest", "PresentationAvailability", "PresentationConnection", "PresentationConnectionAvailableEvent", "PresentationConnectionCloseEvent", "PresentationReceiver", "PresentationConnectionList",
    "DevicePosture", "WakeLock", "WakeLockSentinel", "BatteryManager", "GeolocationPosition", "GeolocationCoordinates",
    "ModelContext", "Tool", "ToolActivatedEvent", "ToolCancelEvent",
    "IdleDetector",
    "EyeDropper",
    "USB", "USBConnectionEvent", "USBDevice", "USBConfiguration", "USBInterface", "USBAlternateInterface", "USBEndpoint", "USBInTransferResult", "USBOutTransferResult", "USBIsochronousInTransferPacket", "USBIsochronousInTransferResult", "USBIsochronousOutTransferPacket", "USBIsochronousOutTransferResult",
    "Bluetooth", "BluetoothDevice", "BluetoothRemoteGATTServer", "BluetoothRemoteGATTService", "BluetoothRemoteGATTCharacteristic", "BluetoothRemoteGATTDescriptor", "BluetoothCharacteristicProperties", "BluetoothManufacturerDataMap", "BluetoothServiceDataMap", "BluetoothAdvertisingEvent", "ValueEvent", "BluetoothDataFilter", "BluetoothManufacturerDataFilter", "BluetoothServiceDataFilter", "BluetoothLEScanFilter", "BluetoothLEScan", "BluetoothPermissionResult", "BluetoothLEScanPermissionResult",
    "Sensor", "SensorErrorEvent", "Accelerometer", "LinearAccelerationSensor", "GravitySensor", "Gyroscope", "Magnetometer", "UncalibratedMagnetometer", "AmbientLightSensor", "ProximitySensor", "OrientationSensor", "AbsoluteOrientationSensor", "RelativeOrientationSensor", "DeviceMotionEvent", "DeviceOrientationEvent", "DeviceMotionEventAcceleration", "DeviceMotionEventRotationRate",
    "MIDIAccess", "MIDIMessageEvent", "MIDIInputMap", "MIDIOutputMap", "MIDIPort", "MIDIInput", "MIDIOutput", "MIDIConnectionEvent",
    // `[SecureContext] readonly attribute CacheStorage caches`: absent rather than an accessor
    // reading undefined, so a page's own `var caches = ...` (fetch/api/request/request-init-001)
    // gets a plain global variable, as in Chrome.
    "caches",
    // `[SecureContext]` WebTransport (webtransport.js).
    "WebTransport", "WebTransportError", "WebTransportBidirectionalStream", "WebTransportDatagramDuplexStream", "WebTransportSendStream", "WebTransportReceiveStream", "WebTransportSendGroup", "WebTransportDatagramsWritable",
    // `[SecureContext]` Device Bound Session Credentials.
    "DeviceBoundSessionRegistrationObserver",
    // `[SecureContext]` WebXR (webxr.rs).
    "XRSystem", "XRSession", "XRRenderState", "XRFrame", "XRSpace", "XRReferenceSpace", "XRBoundedReferenceSpace", "XRView", "XRViewport", "XRRigidTransform", "XRPose", "XRViewerPose", "XRInputSource", "XRInputSourceArray", "XRLayer", "XRWebGLLayer", "XRWebGLBinding", "XRGPUBinding", "XRSessionEvent", "XRInputSourceEvent", "XRInputSourcesChangeEvent", "XRReferenceSpaceEvent", "XRRay", "XRHitTestSource", "XRTransientInputHitTestSource", "XRHitTestResult", "XRTransientInputHitTestResult", "XRAnchor", "XRAnchorSet", "XRPlane", "XRPlaneSet", "XRLightProbe", "XRLightEstimate", "XRDepthInformation", "XRCPUDepthInformation", "XRWebGLDepthInformation", "XRGPUDepthInformation", "XRCamera", "XRHand", "XRJointSpace", "XRJointPose", "XRCompositionLayer", "XRProjectionLayer", "XRQuadLayer", "XRCylinderLayer", "XREquirectLayer", "XRCubeLayer", "XRSubImage", "XRWebGLSubImage", "XRMediaBinding", "XRMediaQuadLayer", "XRMediaCylinderLayer", "XRMediaEquirectLayer", "XRDOMOverlayState", "XRVisibilityMaskChangeEvent", "XRPermissionStatus", "XRLayerEvent",
    // `[SecureContext]` Web Preferences API (preferences.rs).
    "PreferenceManager", "PreferenceObject",
];
/// `Navigator` members that exist only in a secure context.
const NAVIGATOR: &[&str] = &["serviceWorker", "locks", "storageBuckets", "mediaDevices", "credentials", "wakeLock", "devicePosture", "preferences", "getBattery", "ml", "xr", "registerProtocolHandler", "unregisterProtocolHandler", "requestMediaKeySystemAccess", "requestMIDIAccess", "share", "canShare", "keyboard", "virtualKeyboard", "deviceMemory", "presentation", "usb", "bluetooth", "serial", "hid", "managed", "install", "setAppBadge", "clearAppBadge", "cpuPerformance", "getInstalledRelatedApps"];

/// A secure context (HTML): the document and every ancestor document are potentially trustworthy,
/// as the embedder reports it (`PageHooks::is_secure_context`); without one, the realm's origin or the
/// document's URL decides (a sandboxed https document, whose origin is opaque, is still secure).
pub(crate) fn secure(s: &Scope<'_>, page: &PageDom) -> bool {
    if let Some(secure) = page.hooks_secure_context() {
        return secure;
    }
    let trustworthy = |url: &str| pyro_net::Url::parse(url).is_ok_and(|u| pyro_net::is_potentially_trustworthy_url(&u));
    s.realm().origin().is_some_and(|o| trustworthy(&o))
        || page.dom.borrow().document_data(page.document()).ok().is_some_and(|d| trustworthy(&d.url.to_string()))
}

/// [`secure`] for code that has no realm at hand (the input layer): the embedder's answer, else
/// whether the document's URL is potentially trustworthy.
pub(crate) fn secure_page(page: &PageDom) -> bool {
    if let Some(secure) = page.hooks_secure_context() {
        return secure;
    }
    page.dom.borrow().document_data(page.document()).ok().is_some_and(|d| {
        pyro_net::Url::parse(&d.url.to_string()).is_ok_and(|u| pyro_net::is_potentially_trustworthy_url(&u))
    })
}

/// `[SecureContext] readonly attribute SubtleCrypto subtle` on `Crypto`, and the `SubtleCrypto` and
/// `CryptoKey` interfaces: WebIDL leaves a `[SecureContext]` member out of an insecure realm, so
/// `"subtle" in crypto` is false there and an insecure page has no way to name the interfaces (WPT
/// WebCryptoAPI/historical.any.js). Window and dedicated/shared worker globals both use this. The
/// `subtle` getter's own realm check stays as a second guard, and the decision is the realm's
/// secure flag, made natively by the callers, not anything page script can patch.
pub(crate) fn hide_subtle_crypto(s: &Scope<'_>) -> JsResult<()> {
    let global = s.global();
    global.delete("SubtleCrypto")?;
    global.delete("CryptoKey")?;
    s.delete_prototype_members_by_name("Crypto", &["subtle"])
}

/// Restores `SharedArrayBuffer` onto the global when a document becomes cross-origin isolated
/// after its initial realm setup (before any document script runs).
pub fn expose_shared_array_buffer(s: &Scope<'_>) -> JsResult<()> {
    if let Some(sab) = s.kept_value("shared array buffer") {
        if !sab.is_undefined() {
            s.global().set_atom_with("SharedArrayBuffer", sab, pyro_js::sys::kJSPropertyAttributeDontEnum)?;
        }
    }
    Ok(())
}

/// Removes the `[SecureContext]` members above from a window that is not a secure context. Run
/// when the realm is set up.
pub(crate) fn hide_if_insecure(s: &Scope<'_>, page: &PageDom) -> JsResult<()> {
    // `SharedArrayBuffer` is exposed only in cross-origin isolated contexts (HTML).
    if !page.is_cross_origin_isolated() {
        let global = s.global();
        if let Ok(sab) = global.get_atom("SharedArrayBuffer") {
            if !sab.is_undefined() {
                s.keep_value("shared array buffer", sab);
            }
        }
        global.delete("SharedArrayBuffer")?;
    }
    if secure(s, page) {
        return Ok(());
    }
    crate::storage_manager::hide_file_system_globals(s)?;
    let global = s.global();
    for name in GLOBALS {
        global.delete(name)?;
    }
    hide_subtle_crypto(s)?;
    // `caches` is a Window attribute: also off the interface prototype, wherever it is installed. So are the
    // `[SecureContext]` device event handlers (`ondevicemotion`, ...) and `onpointerrawupdate`: the Window's
    // handlers are on the global object itself (WPT pointerevents/pointerevent_pointerrawupdate.html).
    for name in ["ondevicemotion", "ondeviceorientation", "ondeviceorientationabsolute", "onpointerrawupdate"] {
        global.delete(name)?;
    }
    s.delete_prototype_members_by_name(
        "Window",
        &["caches", "ondevicemotion", "ondeviceorientation", "ondeviceorientationabsolute", "onpointerrawupdate"],
    )?;
    // `PointerEvent.getCoalescedEvents()` and `onpointerrawupdate` are `[SecureContext]` too.
    for (interface, members) in [
        ("PointerEvent", &["getCoalescedEvents"][..]),
        ("HTMLMediaElement", &["mediaKeys", "setMediaKeys", "sinkId", "setSinkId"][..]),
        ("Document", &["onpointerrawupdate", "modelContext"][..]),
        ("HTMLElement", &["onpointerrawupdate"][..]),
        ("SVGElement", &["onpointerrawupdate"][..]),
        ("MathMLElement", &["onpointerrawupdate"][..]),
    ] {
        s.delete_prototype_members_by_name(interface, members)?;
    }
    s.delete_prototype_members_by_name("Navigator", NAVIGATOR)?;
    Ok(())
}
