//! Raw bindings to the JavaScriptCore C API.
//!
//! Hand-written (no bindgen/libclang build dependency) from the macOS SDK
//! headers `JSBase.h`, `JSContextRef.h`, `JSStringRef.h`, `JSValueRef.h`,
//! `JSObjectRef.h` and `JSTypedArray.h`. The `spi` module declares functions
//! that are exported by the system framework but only declared in WebKit's
//! private headers; their availability is probed by tests in this crate.
//!
//! Everything here is `unsafe`; the safe layer lives in `pyro-js`.
#![allow(non_camel_case_types, non_upper_case_globals, non_snake_case)]

use std::os::raw::{c_char, c_double, c_int, c_uint, c_void};

macro_rules! opaque {
    ($($name:ident => $ref:ident),* $(,)?) => {$(
        #[repr(C)]
        pub struct $name {
            _private: [u8; 0],
            _pin: core::marker::PhantomData<(*mut u8, core::marker::PhantomPinned)>,
        }
        pub type $ref = *const $name;
    )*};
}

opaque! {
    OpaqueJSContextGroup => JSContextGroupRef,
    OpaqueJSContext => JSContextRef,
    OpaqueJSString => JSStringRef,
    OpaqueJSClass => JSClassRef,
    OpaqueJSPropertyNameArray => JSPropertyNameArrayRef,
    OpaqueJSPropertyNameAccumulator => JSPropertyNameAccumulatorRef,
    OpaqueJSValue => JSValueRef,
    OpaqueJSWeak => JSWeakRef,
    OpaqueJSWeakObjectMap => JSWeakObjectMapRef,
}

pub type JSGlobalContextRef = *mut OpaqueJSContext;
pub type JSObjectRef = *mut OpaqueJSValue;
pub type JSChar = u16;

pub type JSType = c_uint;
pub const kJSTypeUndefined: JSType = 0;
pub const kJSTypeNull: JSType = 1;
pub const kJSTypeBoolean: JSType = 2;
pub const kJSTypeNumber: JSType = 3;
pub const kJSTypeString: JSType = 4;
pub const kJSTypeObject: JSType = 5;
pub const kJSTypeSymbol: JSType = 6;
pub const kJSTypeBigInt: JSType = 7;

pub type JSTypedArrayType = c_uint;
pub const kJSTypedArrayTypeInt8Array: JSTypedArrayType = 0;
pub const kJSTypedArrayTypeInt16Array: JSTypedArrayType = 1;
pub const kJSTypedArrayTypeInt32Array: JSTypedArrayType = 2;
pub const kJSTypedArrayTypeUint8Array: JSTypedArrayType = 3;
pub const kJSTypedArrayTypeUint8ClampedArray: JSTypedArrayType = 4;
pub const kJSTypedArrayTypeUint16Array: JSTypedArrayType = 5;
pub const kJSTypedArrayTypeUint32Array: JSTypedArrayType = 6;
pub const kJSTypedArrayTypeFloat32Array: JSTypedArrayType = 7;
pub const kJSTypedArrayTypeFloat64Array: JSTypedArrayType = 8;
pub const kJSTypedArrayTypeArrayBuffer: JSTypedArrayType = 9;
pub const kJSTypedArrayTypeNone: JSTypedArrayType = 10;
pub const kJSTypedArrayTypeBigInt64Array: JSTypedArrayType = 11;
pub const kJSTypedArrayTypeBigUint64Array: JSTypedArrayType = 12;

pub type JSPropertyAttributes = c_uint;
pub const kJSPropertyAttributeNone: JSPropertyAttributes = 0;
pub const kJSPropertyAttributeReadOnly: JSPropertyAttributes = 1 << 1;
pub const kJSPropertyAttributeDontEnum: JSPropertyAttributes = 1 << 2;
pub const kJSPropertyAttributeDontDelete: JSPropertyAttributes = 1 << 3;

pub type JSClassAttributes = c_uint;
pub const kJSClassAttributeNone: JSClassAttributes = 0;
pub const kJSClassAttributeNoAutomaticPrototype: JSClassAttributes = 1 << 1;
/// Patched JavaScriptCore only (`webkit/patches/0015-impure-named-properties.patch`): the
/// class's hooks answer only names announced with `JSAddImpureProperty`, so its wrappers'
/// lookups stay cacheable. Stock JavaScriptCore ignores the bit.
pub const kJSClassAttributeImpureNamedProperties: JSClassAttributes = 1 << 30;
/// Patched JSC only (`JSForkPrivate.h`; the system framework ignores the
/// bit): the class is never released, so its objects count no reference to
/// it (one atomic word every thread making or sweeping its wrappers writes).
pub const kJSClassAttributeImmortal: JSClassAttributes = 1 << 29;
/// Patched JSC only (patch 0043, `JSForkPrivate.h`; other builds ignore the bit): the
/// wrappers keep their prototype (SetImmutablePrototype) and refuse [[PreventExtensions]], as
/// HTML's Location and cross-origin objects do. `JSObjectSetPrototype` still sets it.
pub const kJSClassAttributeImmutablePrototype: JSClassAttributes = 1 << 28;
/// Patched JSC only (patch 0049, `JSForkPrivate.h`; other builds ignore the bit):
/// wrappers masquerade as `undefined` (`[[IsHTMLDDA]]`, HTML's `HTMLAllCollection`).
pub const kJSClassAttributeMasqueradesAsUndefined: JSClassAttributes = 1 << 27;

pub type JSRelationCondition = c_uint;

pub type JSObjectInitializeCallback = Option<unsafe extern "C" fn(ctx: JSContextRef, object: JSObjectRef)>;
pub type JSObjectFinalizeCallback = Option<unsafe extern "C" fn(object: JSObjectRef)>;
pub type JSObjectHasPropertyCallback =
    Option<unsafe extern "C" fn(ctx: JSContextRef, object: JSObjectRef, name: JSStringRef) -> bool>;
pub type JSObjectGetPropertyCallback = Option<
    unsafe extern "C" fn(
        ctx: JSContextRef,
        object: JSObjectRef,
        name: JSStringRef,
        exception: *mut JSValueRef,
    ) -> JSValueRef,
>;
pub type JSObjectSetPropertyCallback = Option<
    unsafe extern "C" fn(
        ctx: JSContextRef,
        object: JSObjectRef,
        name: JSStringRef,
        value: JSValueRef,
        exception: *mut JSValueRef,
    ) -> bool,
>;
pub type JSObjectDeletePropertyCallback = Option<
    unsafe extern "C" fn(ctx: JSContextRef, object: JSObjectRef, name: JSStringRef, exception: *mut JSValueRef) -> bool,
>;
pub type JSObjectGetPropertyNamesCallback =
    Option<unsafe extern "C" fn(ctx: JSContextRef, object: JSObjectRef, names: JSPropertyNameAccumulatorRef)>;
pub type JSObjectCallAsFunctionCallbackRaw = unsafe extern "C" fn(
    ctx: JSContextRef,
    function: JSObjectRef,
    this: JSObjectRef,
    argc: usize,
    argv: *const JSValueRef,
    exception: *mut JSValueRef,
) -> JSValueRef;
pub type JSObjectCallAsFunctionCallback = Option<JSObjectCallAsFunctionCallbackRaw>;
pub type JSObjectCallAsConstructorCallback = Option<
    unsafe extern "C" fn(
        ctx: JSContextRef,
        constructor: JSObjectRef,
        argc: usize,
        argv: *const JSValueRef,
        exception: *mut JSValueRef,
    ) -> JSObjectRef,
>;
pub type JSObjectHasInstanceCallback = Option<
    unsafe extern "C" fn(
        ctx: JSContextRef,
        constructor: JSObjectRef,
        instance: JSValueRef,
        exception: *mut JSValueRef,
    ) -> bool,
>;
pub type JSObjectConvertToTypeCallback = Option<
    unsafe extern "C" fn(ctx: JSContextRef, object: JSObjectRef, ty: JSType, exception: *mut JSValueRef) -> JSValueRef,
>;
pub type JSTypedArrayBytesDeallocator = Option<unsafe extern "C" fn(bytes: *mut c_void, context: *mut c_void)>;

#[repr(C)]
pub struct JSStaticValue {
    pub name: *const c_char,
    pub getProperty: JSObjectGetPropertyCallback,
    pub setProperty: JSObjectSetPropertyCallback,
    pub attributes: JSPropertyAttributes,
}

#[repr(C)]
pub struct JSStaticFunction {
    pub name: *const c_char,
    pub callAsFunction: JSObjectCallAsFunctionCallback,
    pub attributes: JSPropertyAttributes,
}

#[repr(C)]
pub struct JSClassDefinition {
    pub version: c_int,
    pub attributes: JSClassAttributes,
    pub className: *const c_char,
    pub parentClass: JSClassRef,
    pub staticValues: *const JSStaticValue,
    pub staticFunctions: *const JSStaticFunction,
    pub initialize: JSObjectInitializeCallback,
    pub finalize: JSObjectFinalizeCallback,
    pub hasProperty: JSObjectHasPropertyCallback,
    pub getProperty: JSObjectGetPropertyCallback,
    pub setProperty: JSObjectSetPropertyCallback,
    pub deleteProperty: JSObjectDeletePropertyCallback,
    pub getPropertyNames: JSObjectGetPropertyNamesCallback,
    pub callAsFunction: JSObjectCallAsFunctionCallback,
    pub callAsConstructor: JSObjectCallAsConstructorCallback,
    pub hasInstance: JSObjectHasInstanceCallback,
    pub convertToType: JSObjectConvertToTypeCallback,
}

impl JSClassDefinition {
    /// Equivalent of `kJSClassDefinitionEmpty`.
    pub const EMPTY: JSClassDefinition = JSClassDefinition {
        version: 0,
        attributes: kJSClassAttributeNone,
        className: core::ptr::null(),
        parentClass: core::ptr::null(),
        staticValues: core::ptr::null(),
        staticFunctions: core::ptr::null(),
        initialize: None,
        finalize: None,
        hasProperty: None,
        getProperty: None,
        setProperty: None,
        deleteProperty: None,
        getPropertyNames: None,
        callAsFunction: None,
        callAsConstructor: None,
        hasInstance: None,
        convertToType: None,
    };
}

unsafe extern "C" {
    // JSBase.h
    pub fn JSEvaluateScript(
        ctx: JSContextRef,
        script: JSStringRef,
        this: JSObjectRef,
        source_url: JSStringRef,
        starting_line: c_int,
        exception: *mut JSValueRef,
    ) -> JSValueRef;
    pub fn JSCheckScriptSyntax(
        ctx: JSContextRef,
        script: JSStringRef,
        source_url: JSStringRef,
        starting_line: c_int,
        exception: *mut JSValueRef,
    ) -> bool;
    pub fn JSGarbageCollect(ctx: JSContextRef);

    // JSContextRef.h
    pub fn JSContextGroupCreate() -> JSContextGroupRef;
    pub fn JSContextGroupRetain(group: JSContextGroupRef) -> JSContextGroupRef;
    pub fn JSContextGroupRelease(group: JSContextGroupRef);
    pub fn JSGlobalContextCreate(global_class: JSClassRef) -> JSGlobalContextRef;
    pub fn JSGlobalContextCreateInGroup(group: JSContextGroupRef, global_class: JSClassRef) -> JSGlobalContextRef;
    pub fn JSGlobalContextRetain(ctx: JSGlobalContextRef) -> JSGlobalContextRef;
    pub fn JSGlobalContextRelease(ctx: JSGlobalContextRef);
    pub fn JSContextGetGlobalObject(ctx: JSContextRef) -> JSObjectRef;
    pub fn JSContextGetGroup(ctx: JSContextRef) -> JSContextGroupRef;
    pub fn JSContextGetGlobalContext(ctx: JSContextRef) -> JSGlobalContextRef;
    pub fn JSGlobalContextCopyName(ctx: JSGlobalContextRef) -> JSStringRef;
    pub fn JSGlobalContextSetName(ctx: JSGlobalContextRef, name: JSStringRef);
    pub fn JSGlobalContextIsInspectable(ctx: JSGlobalContextRef) -> bool;
    pub fn JSGlobalContextSetInspectable(ctx: JSGlobalContextRef, inspectable: bool);

    // JSContextRefPrivate.h: JavaScriptCore's sampling profiler (the engine of the JS Self-Profiling API).
    // Enable returns false when this JavaScriptCore was built without it.
    pub fn JSContextGroupEnableSamplingProfiler(group: JSContextGroupRef) -> bool;
    pub fn JSContextGroupDisableSamplingProfiler(group: JSContextGroupRef);
    /// The samples taken since the last call as a JSON string (+1 retained, null when there is no profiler).
    pub fn JSContextGroupTakeSamplesFromSamplingProfiler(group: JSContextGroupRef) -> JSStringRef;

    // JSStringRef.h
    pub fn JSStringCreateWithCharacters(chars: *const JSChar, num_chars: usize) -> JSStringRef;
    pub fn JSStringCreateWithUTF8CString(string: *const c_char) -> JSStringRef;
    pub fn JSStringRetain(string: JSStringRef) -> JSStringRef;
    pub fn JSStringRelease(string: JSStringRef);
    pub fn JSStringGetLength(string: JSStringRef) -> usize;
    pub fn JSStringGetCharactersPtr(string: JSStringRef) -> *const JSChar;
    pub fn JSStringGetMaximumUTF8CStringSize(string: JSStringRef) -> usize;
    pub fn JSStringGetUTF8CString(string: JSStringRef, buffer: *mut c_char, buffer_size: usize) -> usize;
    pub fn JSStringIsEqual(a: JSStringRef, b: JSStringRef) -> bool;
    pub fn JSStringIsEqualToUTF8CString(a: JSStringRef, b: *const c_char) -> bool;

    // JSValueRef.h
    pub fn JSValueGetType(ctx: JSContextRef, value: JSValueRef) -> JSType;
    pub fn JSValueIsUndefined(ctx: JSContextRef, value: JSValueRef) -> bool;
    pub fn JSValueIsNull(ctx: JSContextRef, value: JSValueRef) -> bool;
    pub fn JSValueIsBoolean(ctx: JSContextRef, value: JSValueRef) -> bool;
    pub fn JSValueIsNumber(ctx: JSContextRef, value: JSValueRef) -> bool;
    pub fn JSValueIsString(ctx: JSContextRef, value: JSValueRef) -> bool;
    pub fn JSValueIsSymbol(ctx: JSContextRef, value: JSValueRef) -> bool;
    pub fn JSValueIsBigInt(ctx: JSContextRef, value: JSValueRef) -> bool;
    pub fn JSValueIsObject(ctx: JSContextRef, value: JSValueRef) -> bool;
    pub fn JSValueIsObjectOfClass(ctx: JSContextRef, value: JSValueRef, class: JSClassRef) -> bool;
    pub fn JSValueIsArray(ctx: JSContextRef, value: JSValueRef) -> bool;
    pub fn JSValueIsDate(ctx: JSContextRef, value: JSValueRef) -> bool;
    pub fn JSValueGetTypedArrayType(
        ctx: JSContextRef,
        value: JSValueRef,
        exception: *mut JSValueRef,
    ) -> JSTypedArrayType;
    pub fn JSValueIsEqual(ctx: JSContextRef, a: JSValueRef, b: JSValueRef, exception: *mut JSValueRef) -> bool;
    pub fn JSValueIsStrictEqual(ctx: JSContextRef, a: JSValueRef, b: JSValueRef) -> bool;
    pub fn JSValueIsInstanceOfConstructor(
        ctx: JSContextRef,
        value: JSValueRef,
        constructor: JSObjectRef,
        exception: *mut JSValueRef,
    ) -> bool;
    pub fn JSValueMakeUndefined(ctx: JSContextRef) -> JSValueRef;
    pub fn JSValueMakeNull(ctx: JSContextRef) -> JSValueRef;
    pub fn JSValueMakeBoolean(ctx: JSContextRef, boolean: bool) -> JSValueRef;
    pub fn JSValueMakeNumber(ctx: JSContextRef, number: c_double) -> JSValueRef;
    pub fn JSValueMakeString(ctx: JSContextRef, string: JSStringRef) -> JSValueRef;
    pub fn JSValueMakeSymbol(ctx: JSContextRef, description: JSStringRef) -> JSValueRef;
    pub fn JSValueMakeFromJSONString(ctx: JSContextRef, string: JSStringRef) -> JSValueRef;
    pub fn JSValueCreateJSONString(
        ctx: JSContextRef,
        value: JSValueRef,
        indent: c_uint,
        exception: *mut JSValueRef,
    ) -> JSStringRef;
    pub fn JSValueToBoolean(ctx: JSContextRef, value: JSValueRef) -> bool;
    pub fn JSValueToNumber(ctx: JSContextRef, value: JSValueRef, exception: *mut JSValueRef) -> c_double;
    pub fn JSValueToInt32(ctx: JSContextRef, value: JSValueRef, exception: *mut JSValueRef) -> i32;
    pub fn JSValueToUInt32(ctx: JSContextRef, value: JSValueRef, exception: *mut JSValueRef) -> u32;
    pub fn JSValueToStringCopy(ctx: JSContextRef, value: JSValueRef, exception: *mut JSValueRef) -> JSStringRef;
    pub fn JSValueToObject(ctx: JSContextRef, value: JSValueRef, exception: *mut JSValueRef) -> JSObjectRef;
    pub fn JSValueProtect(ctx: JSContextRef, value: JSValueRef);
    pub fn JSValueUnprotect(ctx: JSContextRef, value: JSValueRef);

    // JSObjectRef.h
    pub fn JSClassCreate(definition: *const JSClassDefinition) -> JSClassRef;
    pub fn JSClassRetain(class: JSClassRef) -> JSClassRef;
    pub fn JSClassRelease(class: JSClassRef);
    pub fn JSObjectMake(ctx: JSContextRef, class: JSClassRef, data: *mut c_void) -> JSObjectRef;
    pub fn JSObjectMakeFunctionWithCallback(
        ctx: JSContextRef,
        name: JSStringRef,
        call: JSObjectCallAsFunctionCallback,
    ) -> JSObjectRef;
    pub fn JSObjectMakeConstructor(
        ctx: JSContextRef,
        class: JSClassRef,
        call: JSObjectCallAsConstructorCallback,
    ) -> JSObjectRef;
    pub fn JSObjectMakeArray(
        ctx: JSContextRef,
        argc: usize,
        argv: *const JSValueRef,
        exception: *mut JSValueRef,
    ) -> JSObjectRef;
    pub fn JSObjectMakeDate(
        ctx: JSContextRef,
        argc: usize,
        argv: *const JSValueRef,
        exception: *mut JSValueRef,
    ) -> JSObjectRef;
    pub fn JSObjectMakeError(
        ctx: JSContextRef,
        argc: usize,
        argv: *const JSValueRef,
        exception: *mut JSValueRef,
    ) -> JSObjectRef;
    pub fn JSObjectMakeRegExp(
        ctx: JSContextRef,
        argc: usize,
        argv: *const JSValueRef,
        exception: *mut JSValueRef,
    ) -> JSObjectRef;
    pub fn JSObjectMakeDeferredPromise(
        ctx: JSContextRef,
        resolve: *mut JSObjectRef,
        reject: *mut JSObjectRef,
        exception: *mut JSValueRef,
    ) -> JSObjectRef;
    pub fn JSObjectMakeFunction(
        ctx: JSContextRef,
        name: JSStringRef,
        param_count: c_uint,
        param_names: *const JSStringRef,
        body: JSStringRef,
        source_url: JSStringRef,
        starting_line: c_int,
        exception: *mut JSValueRef,
    ) -> JSObjectRef;
    pub fn JSObjectGetPrototype(ctx: JSContextRef, object: JSObjectRef) -> JSValueRef;
    pub fn JSObjectSetPrototype(ctx: JSContextRef, object: JSObjectRef, value: JSValueRef);
    pub fn JSObjectHasProperty(ctx: JSContextRef, object: JSObjectRef, name: JSStringRef) -> bool;
    pub fn JSObjectGetProperty(
        ctx: JSContextRef,
        object: JSObjectRef,
        name: JSStringRef,
        exception: *mut JSValueRef,
    ) -> JSValueRef;
    pub fn JSObjectSetProperty(
        ctx: JSContextRef,
        object: JSObjectRef,
        name: JSStringRef,
        value: JSValueRef,
        attributes: JSPropertyAttributes,
        exception: *mut JSValueRef,
    );
    pub fn JSObjectDeleteProperty(
        ctx: JSContextRef,
        object: JSObjectRef,
        name: JSStringRef,
        exception: *mut JSValueRef,
    ) -> bool;
    pub fn JSObjectHasPropertyForKey(
        ctx: JSContextRef,
        object: JSObjectRef,
        key: JSValueRef,
        exception: *mut JSValueRef,
    ) -> bool;
    pub fn JSObjectGetPropertyForKey(
        ctx: JSContextRef,
        object: JSObjectRef,
        key: JSValueRef,
        exception: *mut JSValueRef,
    ) -> JSValueRef;
    pub fn JSObjectSetPropertyForKey(
        ctx: JSContextRef,
        object: JSObjectRef,
        key: JSValueRef,
        value: JSValueRef,
        attributes: JSPropertyAttributes,
        exception: *mut JSValueRef,
    );
    pub fn JSObjectDeletePropertyForKey(
        ctx: JSContextRef,
        object: JSObjectRef,
        key: JSValueRef,
        exception: *mut JSValueRef,
    ) -> bool;
    pub fn JSObjectGetPropertyAtIndex(
        ctx: JSContextRef,
        object: JSObjectRef,
        index: c_uint,
        exception: *mut JSValueRef,
    ) -> JSValueRef;
    pub fn JSObjectSetPropertyAtIndex(
        ctx: JSContextRef,
        object: JSObjectRef,
        index: c_uint,
        value: JSValueRef,
        exception: *mut JSValueRef,
    );
    pub fn JSObjectGetPrivate(object: JSObjectRef) -> *mut c_void;
    pub fn JSObjectSetPrivate(object: JSObjectRef, data: *mut c_void) -> bool;
    pub fn JSObjectIsFunction(ctx: JSContextRef, object: JSObjectRef) -> bool;
    pub fn JSObjectCallAsFunction(
        ctx: JSContextRef,
        object: JSObjectRef,
        this: JSObjectRef,
        argc: usize,
        argv: *const JSValueRef,
        exception: *mut JSValueRef,
    ) -> JSValueRef;
    pub fn JSObjectIsConstructor(ctx: JSContextRef, object: JSObjectRef) -> bool;
    pub fn JSObjectCallAsConstructor(
        ctx: JSContextRef,
        object: JSObjectRef,
        argc: usize,
        argv: *const JSValueRef,
        exception: *mut JSValueRef,
    ) -> JSObjectRef;
    pub fn JSObjectCopyPropertyNames(ctx: JSContextRef, object: JSObjectRef) -> JSPropertyNameArrayRef;
    pub fn JSPropertyNameArrayRetain(array: JSPropertyNameArrayRef) -> JSPropertyNameArrayRef;
    pub fn JSPropertyNameArrayRelease(array: JSPropertyNameArrayRef);
    pub fn JSPropertyNameArrayGetCount(array: JSPropertyNameArrayRef) -> usize;
    pub fn JSPropertyNameArrayGetNameAtIndex(array: JSPropertyNameArrayRef, index: usize) -> JSStringRef;
    pub fn JSPropertyNameAccumulatorAddName(accumulator: JSPropertyNameAccumulatorRef, name: JSStringRef);

    // JSTypedArray.h
    pub fn JSObjectMakeTypedArray(
        ctx: JSContextRef,
        ty: JSTypedArrayType,
        length: usize,
        exception: *mut JSValueRef,
    ) -> JSObjectRef;
    pub fn JSObjectMakeTypedArrayWithBytesNoCopy(
        ctx: JSContextRef,
        ty: JSTypedArrayType,
        bytes: *mut c_void,
        byte_length: usize,
        deallocator: JSTypedArrayBytesDeallocator,
        deallocator_context: *mut c_void,
        exception: *mut JSValueRef,
    ) -> JSObjectRef;
    pub fn JSObjectGetTypedArrayBytesPtr(
        ctx: JSContextRef,
        object: JSObjectRef,
        exception: *mut JSValueRef,
    ) -> *mut c_void;
    pub fn JSObjectGetTypedArrayLength(ctx: JSContextRef, object: JSObjectRef, exception: *mut JSValueRef) -> usize;
    pub fn JSObjectGetTypedArrayByteLength(ctx: JSContextRef, object: JSObjectRef, exception: *mut JSValueRef)
        -> usize;
    pub fn JSObjectGetTypedArrayByteOffset(ctx: JSContextRef, object: JSObjectRef, exception: *mut JSValueRef)
        -> usize;
    pub fn JSObjectGetTypedArrayBuffer(
        ctx: JSContextRef,
        object: JSObjectRef,
        exception: *mut JSValueRef,
    ) -> JSObjectRef;
    pub fn JSObjectMakeArrayBufferWithBytesNoCopy(
        ctx: JSContextRef,
        bytes: *mut c_void,
        byte_length: usize,
        deallocator: JSTypedArrayBytesDeallocator,
        deallocator_context: *mut c_void,
        exception: *mut JSValueRef,
    ) -> JSObjectRef;
    pub fn JSObjectGetArrayBufferBytesPtr(
        ctx: JSContextRef,
        object: JSObjectRef,
        exception: *mut JSValueRef,
    ) -> *mut c_void;
    pub fn JSObjectGetArrayBufferByteLength(
        ctx: JSContextRef,
        object: JSObjectRef,
        exception: *mut JSValueRef,
    ) -> usize;
}

/// Linked against the patched source build (`scripts/jsc/build.sh`) rather
/// than the system framework. Its timers run on WTF's own run loop, not on
/// `CFRunLoop`.
pub const SOURCE_BUILD: bool = cfg!(pyro_jsc_source);

/// Functions exported by the system JavaScriptCore but declared only in
/// WebKit's private headers (`JSWeakPrivate.h`, `JSContextRefPrivate.h`,
/// `JSObjectRefPrivate.h`, `JSBasePrivate.h`). Signatures follow WebKit
/// `Source/JavaScriptCore/API`.
///
/// Against a shared JavaScriptCore (the system framework, or a patched dylib)
/// they are resolved at runtime with `dlsym`, never linked, so a build without
/// one of them still loads; callers must handle `None` and report the
/// capability as unsupported. With the patched build linked statically
/// (`cfg(pyro_jsc_static)`, the default) every one is a linked symbol.
pub mod spi {
    use super::*;
    #[cfg(not(pyro_jsc_static))]
    use std::sync::OnceLock;

    /// A hash of what the linked JavaScriptCore was built from
    /// (`webkit/REVISION` and `webkit/patches` of this checkout).
    pub const JSC_INPUTS_HASH: &str = env!("PYRO_JSC_INPUTS_HASH");

    pub type JSShouldTerminateCallback = Option<unsafe extern "C" fn(ctx: JSContextRef, context: *mut c_void) -> bool>;

    pub type JSWeakCreateFn = unsafe extern "C" fn(group: JSContextGroupRef, object: JSObjectRef) -> JSWeakRef;
    /// A weak handle that also keeps its object alive while `*keep_alive` is
    /// nonzero (patched JSC, `JSWeakCreateKeptWhile`): the collector reads
    /// the byte while marking; the byte must outlive the handle.
    pub type JSWeakCreateKeptWhileFn =
        unsafe extern "C" fn(group: JSContextGroupRef, object: JSObjectRef, keep_alive: *const u8) -> JSWeakRef;
    pub type JSWeakReleaseFn = unsafe extern "C" fn(group: JSContextGroupRef, weak: JSWeakRef);
    /// `JSWeakRelease` of `count` handles under one lock (patched JSC).
    pub type JSWeakReleaseManyFn =
        unsafe extern "C" fn(group: JSContextGroupRef, weaks: *const JSWeakRef, count: usize);
    pub type JSWeakGetObjectFn = unsafe extern "C" fn(weak: JSWeakRef) -> JSObjectRef;
    /// The structure of new wrappers of a class with one prototype in one
    /// global object (patched JSC, `JSWrapperShapeCreate`); null if the class
    /// has none to share.
    pub type JSWrapperShapeRef = *mut c_void;
    pub type JSWrapperShapeCreateFn =
        unsafe extern "C" fn(ctx: JSContextRef, class: JSClassRef, prototype: JSObjectRef) -> JSWrapperShapeRef;
    pub type JSWrapperShapeReleaseFn = unsafe extern "C" fn(group: JSContextGroupRef, shape: JSWrapperShapeRef);
    /// A new wrapper of `shape` with private data `data` (`JSObjectMakeWrapper`):
    /// with `keep_alive`, also its `JSWeakCreateKeptWhile` handle in `*weak`.
    pub type JSObjectMakeWrapperFn = unsafe extern "C" fn(
        ctx: JSContextRef,
        shape: JSWrapperShapeRef,
        data: *mut c_void,
        keep_alive: *const u8,
        weak: *mut JSWeakRef,
    ) -> JSObjectRef;
    /// A tracked wrapper (patch 0029, `JSObjectMakeTrackedWrapper`): an object
    /// of `class` (immortal) with private data `data`, whose cell has no
    /// destructor and no weak handle. `flags[0]` is the host's: while nonzero
    /// the object is kept alive. `flags[1]` is the collector's: nonzero once
    /// the object is dead. Both bytes must outlive the object's entry, which
    /// ends when `data` comes back from `JSContextGroupTakeDeadTrackedWrappers`.
    /// With `shape` (of `class`, of this global object) the object starts with
    /// its structure; otherwise it gets `prototype`.
    pub type JSObjectMakeTrackedWrapperFn = unsafe extern "C" fn(
        ctx: JSContextRef,
        shape: JSWrapperShapeRef,
        class: JSClassRef,
        prototype: JSValueRef,
        data: *mut c_void,
        flags: *mut u8,
    ) -> JSObjectRef;
    /// Dead tracked wrappers not taken yet; any thread, no lock.
    pub type JSContextGroupDeadTrackedWrapperCounterFn =
        unsafe extern "C" fn(group: JSContextGroupRef) -> *const std::sync::atomic::AtomicUsize;
    /// The `data` of up to `capacity` dead (`...TakeDead...`) or of dead and
    /// live (`...TakeAll...`, which ends every entry) tracked wrappers.
    pub type JSContextGroupTakeTrackedWrappersFn =
        unsafe extern "C" fn(group: JSContextGroupRef, buffer: *mut *mut c_void, capacity: usize) -> usize;
    /// Clears `flags[0]` of every live tracked wrapper of `ctx`'s global object.
    pub type JSContextReleaseTrackedWrappersFn = unsafe extern "C" fn(ctx: JSContextRef);
    pub type JSGlobalContextSetUnhandledRejectionCallbackFn =
        unsafe extern "C" fn(ctx: JSGlobalContextRef, function: JSObjectRef, exception: *mut JSValueRef);
    pub type JSContextGroupSetExecutionTimeLimitFn = unsafe extern "C" fn(
        group: JSContextGroupRef,
        limit: c_double,
        callback: JSShouldTerminateCallback,
        context: *mut c_void,
    );
    pub type JSContextGroupClearExecutionTimeLimitFn = unsafe extern "C" fn(group: JSContextGroupRef);
    pub type JSObjectSetPrivatePropertyFn =
        unsafe extern "C" fn(ctx: JSContextRef, object: JSObjectRef, name: JSStringRef, value: JSValueRef) -> bool;
    pub type JSObjectGetPrivatePropertyFn =
        unsafe extern "C" fn(ctx: JSContextRef, object: JSObjectRef, name: JSStringRef) -> JSValueRef;
    pub type JSObjectDeletePrivatePropertyFn =
        unsafe extern "C" fn(ctx: JSContextRef, object: JSObjectRef, name: JSStringRef) -> bool;
    pub type JSReportExtraMemoryCostFn = unsafe extern "C" fn(ctx: JSContextRef, size: usize);
    pub type JSSynchronousGarbageCollectForDebuggingFn = unsafe extern "C" fn(ctx: JSContextRef);
    pub type JSObjectGetProxyTargetFn = unsafe extern "C" fn(object: JSObjectRef) -> JSObjectRef;
    pub type JSObjectGetGlobalContextFn = unsafe extern "C" fn(object: JSObjectRef) -> JSGlobalContextRef;
    /// Patched JavaScriptCore only (`webkit/patches/0002-fork-support.patch`).
    pub type JSPrepareForForkFn = unsafe extern "C" fn(group: JSContextGroupRef, timeout_seconds: c_double) -> bool;
    pub type JSDidForkFn = unsafe extern "C" fn(is_child: bool);
    pub type JSGlobalContextReseedRandomFn = unsafe extern "C" fn(ctx: JSGlobalContextRef);
    /// Patched JavaScriptCore only (`webkit/patches/0003-complete-jit-plans.patch`).
    pub type JSCompleteJITPlansFn = unsafe extern "C" fn(group: JSContextGroupRef, wait: bool);
    /// Patched JavaScriptCore only (`webkit/patches/0030-first-vm-no-bundle-no-time-zone-table.patch`).
    pub type JSPrepareTimeZonesFn = unsafe extern "C" fn();
    /// Patched JavaScriptCore only (`webkit/patches/0006-vm-time-zone.patch`).
    pub type JSSetWrapperPropertyAddedCallbackFn =
        unsafe extern "C" fn(callback: Option<unsafe extern "C" fn(JSContextRef, JSObjectRef)>);
    pub type JSContextGroupSetTimeZoneFn = unsafe extern "C" fn(group: JSContextGroupRef, id: *const c_char) -> bool;
    pub type JSNamedPropertyFilter =
        unsafe extern "C" fn(ctx: JSContextRef, characters: *const c_void, length: usize, is_8bit: bool) -> bool;
    /// Patched JavaScriptCore only (`webkit/patches/0015-impure-named-properties.patch`).
    pub type JSAddImpurePropertyFn = unsafe extern "C" fn(ctx: JSContextRef, name: JSStringRef);
    /// Patched JavaScriptCore only (`webkit/patches/0004-named-properties-object.patch`).
    /// Patch 0033: the global of `ctx` becomes the target of `proxy`, another
    /// context's global proxy, which becomes its `globalThis` (a WindowProxy that
    /// follows its frame to the next document). False when `proxy` is not one.
    pub type JSGlobalContextAdoptGlobalProxyFn =
        unsafe extern "C" fn(ctx: JSGlobalContextRef, proxy: JSObjectRef) -> bool;
    pub type JSGlobalContextInstallNamedPropertiesFn = unsafe extern "C" fn(
        ctx: JSGlobalContextRef,
        filter: JSNamedPropertyFilter,
        getter: JSObjectGetPropertyCallback,
    );
    /// Patch 0041: re-links the global of `ctx` (whose prototype is its named properties object)
    /// as global -> `interface_prototype` -> named properties object -> `parent_prototype`,
    /// keeping its global proxy. False, changing nothing, when it cannot.
    pub type JSGlobalContextSetNamedPropertiesChainFn = unsafe extern "C" fn(
        ctx: JSGlobalContextRef,
        interface_prototype: JSObjectRef,
        parent_prototype: JSObjectRef,
    ) -> bool;
    /// Patch 0043: the global proxy of `ctx` refuses [[PreventExtensions]] (a WindowProxy).
    pub type JSGlobalContextSetGlobalProxyRefusesPreventExtensionsFn = unsafe extern "C" fn(ctx: JSGlobalContextRef);

    /// Patch 0035: an object passed to eval as code (a TrustedScript), as a new
    /// string the caller releases, or null to leave it unevaluated.
    pub type JSCodeForEvalCallback =
        unsafe extern "C" fn(ctx: JSContextRef, value: JSObjectRef, exception: *mut JSValueRef) -> JSStringRef;
    /// Patch 0035: whether `code` may compile (`compilation_type` 0 Function, with
    /// the constructor's arguments, 1 direct eval, 2 indirect eval).
    pub type JSCanCompileStringsCallback = unsafe extern "C" fn(
        ctx: JSContextRef,
        compilation_type: c_int,
        code: JSStringRef,
        argument_count: usize,
        arguments: *const JSValueRef,
        exception: *mut JSValueRef,
    ) -> bool;
    pub type JSGlobalContextSetCompileStringsCallbacksFn = unsafe extern "C" fn(
        ctx: JSGlobalContextRef,
        code_for_eval: Option<JSCodeForEvalCallback>,
        can_compile_strings: Option<JSCanCompileStringsCallback>,
    ) -> bool;
    /// Patch 0035: 0 none, 1 report-only, 2 enforced, 3 enforced with eval enabled.
    pub type JSGlobalContextSetTrustedTypesEnforcementFn = unsafe extern "C" fn(ctx: JSGlobalContextRef, enforcement: c_int);
    /// Patch 0036: HTML's HostPromiseRejectionTracker. Called as it happens when a promise of the
    /// realm is rejected without a handler (`operation` 0) and when a handler is first added to a
    /// rejected promise (1), with the promise and its reason. It may not run JavaScript.
    pub type JSPromiseRejectionTrackerCallback =
        unsafe extern "C" fn(ctx: JSContextRef, promise: JSObjectRef, reason: JSValueRef, operation: c_int);
    /// `operations`: the operations the callback is called for, a bit each (`1 << operation`).
    pub type JSGlobalContextSetPromiseRejectionTrackerFn = unsafe extern "C" fn(
        ctx: JSGlobalContextRef,
        callback: Option<JSPromiseRejectionTrackerCallback>,
        operations: std::os::raw::c_uint,
    ) -> bool;
    /// Patch 0042: called inside a class's `deleteProperty` callback that then
    /// returns `false`, makes the delete fail (`false`, a `TypeError` in strict
    /// mode code) instead of running the ordinary `[[Delete]]`.
    pub type JSObjectRefuseDeletePropertyFn = unsafe extern "C" fn(ctx: JSContextRef);
    /// Patch 0051: marks a `ProxyObject` (`WindowProxy` / cross-origin `Location`) as
    /// refusing private elements (HTML `HostEnsureCanAddPrivateElement`).
    pub type JSObjectRefusePrivateElementsFn = unsafe extern "C" fn(ctx: JSContextRef, object: JSObjectRef);
    /// Patch 0052: `[[DefineOwnProperty]]` callback for a `JSClass`.
    pub type JSClassDefineOwnPropertyCallback = Option<
        unsafe extern "C" fn(
            ctx: JSContextRef,
            object: JSObjectRef,
            property_name: JSStringRef,
            is_accessor: bool,
            should_throw: bool,
            result: *mut bool,
            exception: *mut JSValueRef,
        ) -> bool,
    >;
    pub type JSClassSetDefineOwnPropertyCallbackFn =
        unsafe extern "C" fn(js_class: JSClassRef, callback: JSClassDefineOwnPropertyCallback);
    pub type JSClassSetIndexedWritableFn =
        unsafe extern "C" fn(js_class: JSClassRef, writable: bool);
    pub type JSClassSetNonEnumerablePropertyNamesCallbackFn =
        unsafe extern "C" fn(js_class: JSClassRef, callback: JSObjectGetPropertyNamesCallback);
    /// Patch 0056: thread-safe SharedArrayBuffer backing contents sharing.
    pub type JSObjectCopySharedArrayBufferContentsFn =
        unsafe extern "C" fn(ctx: JSContextRef, object: JSObjectRef) -> *mut c_void;
    pub type JSReleaseSharedArrayBufferContentsFn = unsafe extern "C" fn(handle: *mut c_void);
    pub type JSObjectMakeSharedArrayBufferWithContentsFn = unsafe extern "C" fn(
        ctx: JSContextRef,
        handle: *mut c_void,
        exception: *mut JSValueRef,
    ) -> JSObjectRef;
    /// Patch 0057: cross-origin WindowProxy delegation when caller and target global are cross-origin.
    pub type JSCrossOriginGlobalProxyDelegateCallback = unsafe extern "C" fn(
        caller_ctx: JSContextRef,
        proxy: JSObjectRef,
        target_global: JSContextRef,
        info: *mut c_void,
    ) -> JSObjectRef;
    pub type JSContextGroupSetCrossOriginGlobalProxyDelegateCallbackFn = unsafe extern "C" fn(
        group: JSContextGroupRef,
        callback: Option<JSCrossOriginGlobalProxyDelegateCallback>,
        info: *mut c_void,
    );
    pub type JSGlobalContextSetMayBeCrossOriginFn =
        unsafe extern "C" fn(ctx: JSContextRef, may_be_cross_origin: bool);

    /// Patch 0059: API lock sessions, explicit microtask drain, value layout, and bulk SPIs.
    pub type JSLockSessionBeginFn = unsafe extern "C" fn(ctx: JSContextRef);
    pub type JSLockSessionEndFn = unsafe extern "C" fn(ctx: JSContextRef);
    pub type JSLockSessionBeginGroupFn = unsafe extern "C" fn(group: JSContextGroupRef);
    pub type JSLockSessionEndGroupFn = unsafe extern "C" fn(group: JSContextGroupRef);
    pub type JSContextGroupDrainMicrotasksFn = unsafe extern "C" fn(group: JSContextGroupRef);

    /// Cell type layout exported by `JSGetValueLayout` (patch 0059).
    #[repr(C)]
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct JSValueLayout {
        pub cell_type_offset: u8,
        pub string_type: u8,
        pub symbol_type: u8,
        pub heap_big_int_type: u8,
        pub first_object_type: u8,
        pub last_object_type: u8,
    }
    pub type JSGetValueLayoutFn = unsafe extern "C" fn(out: *mut JSValueLayout);

    pub type JSObjectCopyIndexedValuesFn = unsafe extern "C" fn(
        ctx: JSContextRef,
        object: JSObjectRef,
        start: c_uint,
        count: usize,
        out_values: *mut JSValueRef,
        exception: *mut JSValueRef,
    ) -> usize;
    pub type JSObjectCopyOwnEnumerableEntriesFn = unsafe extern "C" fn(
        ctx: JSContextRef,
        object: JSObjectRef,
        out_keys: *mut JSStringRef,
        out_values: *mut JSValueRef,
        capacity: usize,
        exception: *mut JSValueRef,
    ) -> usize;
    pub type JSValueProtectManyFn =
        unsafe extern "C" fn(ctx: JSContextRef, values: *const JSValueRef, count: usize);
    pub type JSValueUnprotectManyFn =
        unsafe extern "C" fn(ctx: JSContextRef, values: *const JSValueRef, count: usize);

    /// Patch 0040: called whenever a VM's deferred work (the settling of WebAssembly.compile,
    /// instantiate and their streaming forms) is scheduled, from any thread and with JavaScriptCore
    /// locks held: it may only wake the embedder's loop.
    pub type JSDeferredWorkCallback = unsafe extern "C" fn(info: *mut c_void);
    /// A later call replaces the callback; `None` removes it.
    pub type JSContextGroupSetDeferredWorkCallbackFn =
        unsafe extern "C" fn(group: JSContextGroupRef, callback: Option<JSDeferredWorkCallback>, info: *mut c_void);
    /// Runs the group's ready deferred work on its VM's thread; true while work is still pending.
    pub type JSContextGroupRunDeferredWorkFn = unsafe extern "C" fn(group: JSContextGroupRef) -> bool;

    /// A custom accessor's getter (patched JSC, `JSObjectSetCustomAccessor`):
    /// called by inline caches with the receiver as `this_value` (any value,
    /// not only objects of the class) and the property name's unique string
    /// pointer. Throws with `JSContextThrowException` and returns undefined.
    ///
    /// On Windows x86_64, JSC invokes `GetValueFunc`/`PutValueFunc` with System V
    /// calling convention (`SYSV_ABI`).
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    pub type JSCustomGetterCallback =
        unsafe extern "sysv64" fn(ctx: JSContextRef, this_value: JSValueRef, uid: *const c_void) -> JSValueRef;
    #[cfg(not(all(target_os = "windows", target_arch = "x86_64")))]
    pub type JSCustomGetterCallback =
        unsafe extern "C" fn(ctx: JSContextRef, this_value: JSValueRef, uid: *const c_void) -> JSValueRef;
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    pub type JSCustomSetterCallback =
        unsafe extern "sysv64" fn(ctx: JSContextRef, this_value: JSValueRef, value: JSValueRef, uid: *const c_void) -> bool;
    #[cfg(not(all(target_os = "windows", target_arch = "x86_64")))]
    pub type JSCustomSetterCallback =
        unsafe extern "C" fn(ctx: JSContextRef, this_value: JSValueRef, value: JSValueRef, uid: *const c_void) -> bool;
    pub type JSObjectSetCustomAccessorFn = unsafe extern "C" fn(
        ctx: JSContextRef,
        object: JSObjectRef,
        name: JSStringRef,
        getter: Option<JSCustomGetterCallback>,
        setter: Option<JSCustomSetterCallback>,
        attributes: JSPropertyAttributes,
    ) -> bool;
    /// A constant accessor (patched JSC, `JSObjectSetConstantAccessor`): a
    /// non-configurable accessor of `object` whose reads on it yield `value`
    /// with no callback, and which the DFG folds to `value`. Set once.
    pub type JSObjectSetConstantAccessorFn = unsafe extern "C" fn(
        ctx: JSContextRef,
        object: JSObjectRef,
        name: JSStringRef,
        value: JSValueRef,
        setter: Option<JSCustomSetterCallback>,
        attributes: JSPropertyAttributes,
    ) -> bool;
    /// What makes a lazy constant accessor's value on its first read
    /// (`JSConstantAccessorInitializer`): `ctx` is the realm of `object`, the
    /// holder. The value, or null with `*exception` set.
    pub type JSConstantAccessorInitializer = unsafe extern "C" fn(
        ctx: JSContextRef,
        object: JSObjectRef,
        name: JSStringRef,
        exception: *mut JSValueRef,
    ) -> JSValueRef;
    /// Sets the process's initializer of lazy constant accessors (patched JSC,
    /// `JSSetConstantAccessorInitializer`).
    pub type JSSetConstantAccessorInitializerFn =
        unsafe extern "C" fn(initializer: Option<JSConstantAccessorInitializer>);
    /// A constant accessor whose value the initializer makes on the first
    /// read (patched JSC, `JSObjectSetLazyConstantAccessor`): the same
    /// non-configurable property from the start. Set once.
    pub type JSObjectSetLazyConstantAccessorFn = unsafe extern "C" fn(
        ctx: JSContextRef,
        object: JSObjectRef,
        name: JSStringRef,
        setter: Option<JSCustomSetterCallback>,
        attributes: JSPropertyAttributes,
    ) -> bool;
    /// Releases the values of `object`'s constant accessors as its realm is
    /// torn down (patched JSC, `JSObjectClearConstantAccessors`): reads of
    /// them throw from then on, lazy ones' too.
    pub type JSObjectClearConstantAccessorsFn = unsafe extern "C" fn(ctx: JSContextRef, object: JSObjectRef);
    pub type JSContextThrowExceptionFn = unsafe extern "C" fn(ctx: JSContextRef, exception: JSValueRef);
    /// A fast getter (patched JSC, `JSObjectSetFastGetter`): what the JITs
    /// call in place of the custom getter once they have proved the receiver
    /// is a C API wrapper object, with its private data and `context`.
    pub type JSFastGetterCallback = unsafe extern "C" fn(
        ctx: JSContextRef,
        this_object: JSObjectRef,
        private_data: *mut c_void,
        context: *mut c_void,
    ) -> JSValueRef;
    pub const kJSFastGetterResultAny: c_int = 0;
    pub const kJSFastGetterResultNumber: c_int = 1;
    pub const kJSFastGetterResultBoolean: c_int = 2;
    pub const kJSFastGetterResultString: c_int = 3;
    pub const kJSFastGetterResultObjectOrNull: c_int = 4;
    pub type JSObjectSetFastGetterFn = unsafe extern "C" fn(
        ctx: JSContextRef,
        object: JSObjectRef,
        name: JSStringRef,
        getter: Option<JSCustomGetterCallback>,
        setter: Option<JSCustomSetterCallback>,
        attributes: JSPropertyAttributes,
        fast_getter: Option<JSFastGetterCallback>,
        context: *mut c_void,
        result_type: c_int,
        reads_only: bool,
    ) -> bool;
    /// Indexed property callbacks of a class (`JSClassSetIndexedCallbacks`).
    pub type JSObjectGetPropertyByIndexCallback = unsafe extern "C" fn(
        ctx: JSContextRef,
        object: JSObjectRef,
        index: c_uint,
        exception: *mut JSValueRef,
    ) -> JSValueRef;
    pub type JSObjectSetPropertyByIndexCallback = unsafe extern "C" fn(
        ctx: JSContextRef,
        object: JSObjectRef,
        index: c_uint,
        value: JSValueRef,
        exception: *mut JSValueRef,
    ) -> bool;
    pub type JSClassSetIndexedCallbacksFn = unsafe extern "C" fn(
        class: JSClassRef,
        get: Option<JSObjectGetPropertyByIndexCallback>,
        set: Option<JSObjectSetPropertyByIndexCallback>,
    );
    /// Names a class's wrappers have as own properties while the
    /// prototype's accessors serve reads (`JSClassSetOwnPropertyNames`,
    /// patch 0024). `get_value` gives an answered name's value when a
    /// descriptor or a copy reads it (null, or no callback: a `[[Get]]`).
    pub const kJSOwnPropertyNameListed: u8 = 1;
    pub const kJSOwnPropertyNameDontEnum: u8 = 2;
    pub const kJSOwnPropertyNameAnswered: u8 = 4;
    pub type JSClassSetOwnPropertyNamesFn = unsafe extern "C" fn(
        class: JSClassRef,
        names: *const *const c_char,
        flags: *const u8,
        count: usize,
        get_value: JSObjectGetPropertyCallback,
    );
    /// A function object with embedder data (`JSObjectMakeFunctionWithCallbackAndData`).
    pub type JSObjectCallAsFunctionWithDataCallback = unsafe extern "C" fn(
        ctx: JSContextRef,
        function: JSObjectRef,
        this: JSObjectRef,
        argc: usize,
        argv: *const JSValueRef,
        data: *mut c_void,
        exception: *mut JSValueRef,
    ) -> JSValueRef;
    pub type JSObjectMakeFunctionWithCallbackAndDataFn = unsafe extern "C" fn(
        ctx: JSContextRef,
        name: JSStringRef,
        length: c_uint,
        callback: Option<JSObjectCallAsFunctionWithDataCallback>,
        data: *mut c_void,
    ) -> JSObjectRef;
    pub type JSObjectGetFunctionDataFn = unsafe extern "C" fn(object: JSObjectRef) -> *mut c_void;
    pub type JSContextGroupReleaseFreeMemoryFn = unsafe extern "C" fn(group: JSContextGroupRef);
    pub type JSContextGroupDeleteAllCodeFn = unsafe extern "C" fn(group: JSContextGroupRef);
    /// `JSGetMemoryUsageStatistics` (JSContextRefPrivate.h): an object with
    /// `heapSize`, `heapCapacity`, `extraMemorySize`, `objectCount`,
    /// `protectedObjectCount`, `globalObjectCount` and
    /// `protectedGlobalObjectCount` of the context's VM.
    pub type JSGetMemoryUsageStatisticsFn = unsafe extern "C" fn(ctx: JSContextRef) -> JSObjectRef;
    /// Freed allocator pages are replaced by fresh mappings (they leave the
    /// resident set at once) instead of being `madvise`d.
    pub type JSSetDecommitReplacesPagesFn = unsafe extern "C" fn(enable: bool);
    /// A string value's characters without a copy: `length` units, Latin-1
    /// bytes when `is_8bit`, else UTF-16. Valid while the value is reachable
    /// and no JavaScript runs; null for a non-string.
    pub type JSValueGetStringCharactersFn = unsafe extern "C" fn(
        ctx: JSContextRef,
        value: JSValueRef,
        length: *mut usize,
        is_8bit: *mut bool,
    ) -> *const c_void;
    /// A string value made from `length` Latin-1 bytes, copied once into the
    /// string (patched JSC, `webkit/patches/0016-direct-strings.patch`):
    /// `JSValueMakeString` without the `JSStringRef` and its two copies. Null
    /// when `length` exceeds JavaScript's longest string. Takes the API lock
    /// only when the caller does not hold it.
    pub type JSValueMakeStringLatin1Fn =
        unsafe extern "C" fn(ctx: JSContextRef, characters: *const u8, length: usize) -> JSValueRef;
    /// [`JSValueMakeStringLatin1Fn`] for UTF-16 code units (unpaired
    /// surrogates kept).
    pub type JSValueMakeStringUTF16Fn =
        unsafe extern "C" fn(ctx: JSContextRef, characters: *const JSChar, length: usize) -> JSValueRef;
    /// `JSStringCreateWithCharacters` for Latin-1 bytes: an 8-bit string,
    /// nothing decoded (patched JSC, 0016).
    pub type JSStringCreateWithLatin1CharactersFn =
        unsafe extern "C" fn(characters: *const u8, length: usize) -> JSStringRef;
    /// A string's characters as it stores them (patched JSC, 0016): `length`
    /// units, Latin-1 bytes when `is_8bit`, else UTF-16, valid while the
    /// string is retained (`JSStringGetCharactersPtr` widens an 8-bit string
    /// into a second copy the string keeps). May be null when empty.
    pub type JSStringGetStoredCharactersFn =
        unsafe extern "C" fn(string: JSStringRef, length: *mut usize, is_8bit: *mut bool) -> *const c_void;

    /// A source of block coverage (patched JSC, `webkit/patches/0019-block-coverage.patch`):
    /// its id, the global object it first ran in (an identity only), URL (a
    /// `//# sourceURL=` comment wins), the URL of the code that made it (eval,
    /// `new Function`; may be null), text (null from `JSContextGroupTakeCoverage`)
    /// and whether it is a module. Valid for the callback only.
    #[repr(C)]
    #[derive(Debug, Clone, Copy)]
    pub struct JSCoverageSource {
        pub source_id: isize,
        pub global: JSGlobalContextRef,
        pub url: JSStringRef,
        pub origin_url: JSStringRef,
        pub source: JSStringRef,
        pub is_module: bool,
    }
    /// One basic block: UTF-16 source offsets, `end` inclusive, and how often it ran.
    #[repr(C)]
    #[derive(Debug, Clone, Copy)]
    pub struct JSCoverageBlock {
        pub start: i32,
        pub end: i32,
        pub count: u64,
    }
    /// A function declared by code compiled while coverage was on: `end` is
    /// its closing brace; `name` is null when anonymous.
    #[repr(C)]
    #[derive(Debug, Clone, Copy)]
    pub struct JSCoverageFunction {
        pub start: u32,
        pub end: u32,
        pub executed: bool,
        pub name: JSStringRef,
    }
    pub type JSCoverageSourceCallback = unsafe extern "C" fn(
        data: *mut c_void,
        source: *const JSCoverageSource,
        blocks: *const JSCoverageBlock,
        block_count: usize,
        functions: *const JSCoverageFunction,
        function_count: usize,
    );
    /// Counted on/off of block coverage for a VM; the first enable and the
    /// last disable recompile all code once no JavaScript runs.
    pub type JSContextGroupSetCoverageEnabledFn = unsafe extern "C" fn(group: JSContextGroupRef, enabled: bool);
    /// The sources first compiled after the first `*cursor` ones, with text.
    pub type JSContextGroupCoverageNewSourcesFn = unsafe extern "C" fn(
        group: JSContextGroupRef,
        cursor: *mut usize,
        callback: JSCoverageSourceCallback,
        data: *mut c_void,
    );
    /// Every source with what ran, without text.
    pub type JSContextGroupTakeCoverageFn =
        unsafe extern "C" fn(group: JSContextGroupRef, callback: JSCoverageSourceCallback, data: *mut c_void);

    /// A source text with what a bytecode cache holds for it (patch 0031).
    ///
    /// The bytecode is trusted: bytes that `JSBytecodeCacheGenerate` did not
    /// make for exactly this text, kind and [`JSBytecodeCacheVersionFn`] value
    /// are memory-unsafe to hand over.
    #[repr(C)]
    #[derive(Debug, Clone, Copy)]
    pub struct JSCachedSource {
        /// Latin-1 bytes when `source_is_8bit`, else UTF-16 code units.
        pub source: *const c_void,
        /// In characters.
        pub source_length: usize,
        pub source_is_8bit: bool,
        /// `None`: the text is copied. Otherwise it is borrowed until
        /// `release(release_info)`, called exactly once whatever the callee
        /// returns, on any thread (a collector's included).
        pub release: Option<unsafe extern "C" fn(info: *mut c_void)>,
        pub release_info: *mut c_void,
        /// The hash a [`JSBytecodeCacheSink`] was given for the text, or 0.
        pub source_hash: c_uint,
        /// A file whose first `bytecode_length` bytes are the bytecode, or -1.
        /// Mapped by the callee; the descriptor stays the caller's.
        pub bytecode_file_descriptor: c_int,
        pub bytecode_length: usize,
        /// A module's record, or null. Copied.
        pub module_record: *const u8,
        pub module_record_length: usize,
    }
    /// Changes with the JavaScriptCore build and the options bytecode depends on.
    pub type JSBytecodeCacheVersionFn = unsafe extern "C" fn() -> u64;
    /// `JSEvaluateScript` for a [`JSCachedSource`].
    pub type JSEvaluateScriptCachedFn = unsafe extern "C" fn(
        ctx: JSContextRef,
        source: *const JSCachedSource,
        this_object: JSObjectRef,
        source_url: JSStringRef,
        starting_line_number: c_int,
        exception: *mut JSValueRef,
    ) -> JSValueRef;
    /// The module source of a [`JSCachedSource`].
    pub type JSModuleSourceCreateCachedFn = unsafe extern "C" fn(
        ctx: JSContextRef,
        source: *const JSCachedSource,
        url: JSStringRef,
        exception: *mut JSValueRef,
    ) -> JSValueRef;
    /// `pyro_jsc_module_precompile` for a [`JSCachedSource`]: record and code
    /// come from the cache where it has them.
    pub type JSModuleSourcePrecompileCachedFn =
        unsafe extern "C" fn(ctx: JSContextRef, source: *const JSCachedSource, url: JSStringRef) -> bool;
    /// Receives what `JSBytecodeCacheGenerate` made; the bytes are valid
    /// during the call. `module_record` is null for a script.
    pub type JSBytecodeCacheSink = unsafe extern "C" fn(
        info: *mut c_void,
        bytecode: *const u8,
        bytecode_length: usize,
        module_record: *const u8,
        module_record_length: usize,
        source_hash: c_uint,
    );
    /// Compiles a source with every function in it and calls `sink` once.
    /// Runs nothing. False for a source that does not parse.
    pub type JSBytecodeCacheGenerateFn = unsafe extern "C" fn(
        ctx: JSContextRef,
        source: *const JSCachedSource,
        url: JSStringRef,
        module: bool,
        sink: JSBytecodeCacheSink,
        info: *mut c_void,
    ) -> bool;
    /// Counters of a context group's cached sources.
    #[repr(C)]
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct JSBytecodeCacheStats {
        /// Scripts and modules whose code was decoded from cached bytecode,
        /// and those whose bytecode JavaScriptCore refused.
        pub code_accepted: usize,
        pub code_rejected: usize,
        /// Modules whose record came from the cache, and refused records.
        pub record_accepted: usize,
        pub record_rejected: usize,
    }
    pub type JSContextGroupGetBytecodeCacheStatsFn =
        unsafe extern "C" fn(group: JSContextGroupRef, stats: *mut JSBytecodeCacheStats);

    /// See [`Spi::bytecode_cache`].
    #[derive(Debug, Clone, Copy)]
    pub struct BytecodeCacheSpi {
        pub version: JSBytecodeCacheVersionFn,
        pub evaluate: JSEvaluateScriptCachedFn,
        pub module_source: JSModuleSourceCreateCachedFn,
        pub precompile: JSModuleSourcePrecompileCachedFn,
        pub generate: JSBytecodeCacheGenerateFn,
        pub stats: JSContextGroupGetBytecodeCacheStatsFn,
    }

    /// See [`Spi::tracked`].
    #[derive(Debug, Clone, Copy)]
    pub struct TrackedWrappers {
        pub make: JSObjectMakeTrackedWrapperFn,
        pub dead_counter: JSContextGroupDeadTrackedWrapperCounterFn,
        pub take_dead: JSContextGroupTakeTrackedWrappersFn,
        pub take_all: JSContextGroupTakeTrackedWrappersFn,
        pub release: JSContextReleaseTrackedWrappersFn,
    }

    /// Runtime-resolved SPI table. Each entry is `None` when the running
    /// JavaScriptCore does not export the symbol.
    #[derive(Debug, Clone, Copy)]
    pub struct Spi {
        pub weak_create: Option<JSWeakCreateFn>,
        pub weak_create_kept_while: Option<JSWeakCreateKeptWhileFn>,
        pub weak_release: Option<JSWeakReleaseFn>,
        pub weak_release_many: Option<JSWeakReleaseManyFn>,
        pub weak_get_object: Option<JSWeakGetObjectFn>,
        pub wrapper_shape_create: Option<JSWrapperShapeCreateFn>,
        pub wrapper_shape_release: Option<JSWrapperShapeReleaseFn>,
        pub object_make_wrapper: Option<JSObjectMakeWrapperFn>,
        pub object_make_tracked_wrapper: Option<JSObjectMakeTrackedWrapperFn>,
        pub dead_tracked_wrapper_counter: Option<JSContextGroupDeadTrackedWrapperCounterFn>,
        pub take_dead_tracked_wrappers: Option<JSContextGroupTakeTrackedWrappersFn>,
        pub take_all_tracked_wrappers: Option<JSContextGroupTakeTrackedWrappersFn>,
        pub release_tracked_wrappers: Option<JSContextReleaseTrackedWrappersFn>,
        pub set_unhandled_rejection_callback: Option<JSGlobalContextSetUnhandledRejectionCallbackFn>,
        pub set_execution_time_limit: Option<JSContextGroupSetExecutionTimeLimitFn>,
        pub clear_execution_time_limit: Option<JSContextGroupClearExecutionTimeLimitFn>,
        pub set_private_property: Option<JSObjectSetPrivatePropertyFn>,
        pub get_private_property: Option<JSObjectGetPrivatePropertyFn>,
        pub delete_private_property: Option<JSObjectDeletePrivatePropertyFn>,
        pub report_extra_memory_cost: Option<JSReportExtraMemoryCostFn>,
        pub synchronous_gc_for_debugging: Option<JSSynchronousGarbageCollectForDebuggingFn>,
        pub get_proxy_target: Option<JSObjectGetProxyTargetFn>,
        pub get_object_global_context: Option<JSObjectGetGlobalContextFn>,
        pub prepare_for_fork: Option<JSPrepareForForkFn>,
        pub did_fork: Option<JSDidForkFn>,
        pub reseed_random: Option<JSGlobalContextReseedRandomFn>,
        pub complete_jit_plans: Option<JSCompleteJITPlansFn>,
        pub prepare_time_zones: Option<JSPrepareTimeZonesFn>,
        pub set_time_zone: Option<JSContextGroupSetTimeZoneFn>,
        pub set_wrapper_property_added: Option<JSSetWrapperPropertyAddedCallbackFn>,
        pub install_named_properties: Option<JSGlobalContextInstallNamedPropertiesFn>,
        /// Patch 0041: WebIDL's chain for a window with a named properties object.
        pub set_named_properties_chain: Option<JSGlobalContextSetNamedPropertiesChainFn>,
        /// Patch 0043: a window's global proxy refuses [[PreventExtensions]].
        pub set_global_proxy_refuses_prevent_extensions:
            Option<JSGlobalContextSetGlobalProxyRefusesPreventExtensionsFn>,
        pub adopt_global_proxy: Option<JSGlobalContextAdoptGlobalProxyFn>,
        pub add_impure_property: Option<JSAddImpurePropertyFn>,
        pub set_custom_accessor: Option<JSObjectSetCustomAccessorFn>,
        /// Patch 0034 (`JSObjectSetCustomValue`): a custom accessor that reads as a data property.
        pub set_custom_value: Option<JSObjectSetCustomAccessorFn>,
        /// Patch 0035: Trusted Types hooks for eval and Function.
        pub set_compile_strings_callbacks: Option<JSGlobalContextSetCompileStringsCallbacksFn>,
        pub set_trusted_types_enforcement: Option<JSGlobalContextSetTrustedTypesEnforcementFn>,
        /// Patch 0036: the promise rejection tracker (Reject and Handle).
        pub set_promise_rejection_tracker: Option<JSGlobalContextSetPromiseRejectionTrackerFn>,
        /// Patch 0040: the VM's deferred work, which settles WebAssembly promises.
        pub set_deferred_work_callback: Option<JSContextGroupSetDeferredWorkCallbackFn>,
        pub run_deferred_work: Option<JSContextGroupRunDeferredWorkFn>,
        /// Patch 0042: a `deleteProperty` callback refuses the delete.
        pub refuse_delete_property: Option<JSObjectRefuseDeletePropertyFn>,
        /// Patch 0051: refuse private elements on a `ProxyObject`.
        pub refuse_private_elements: Option<JSObjectRefusePrivateElementsFn>,
        /// Patch 0052/0054: `[[DefineOwnProperty]]` callback for a `JSClass`.
        pub class_set_define_own_property: Option<JSClassSetDefineOwnPropertyCallbackFn>,
        /// Patch 0054: mark indexed properties as writable on a `JSClass`.
        pub class_set_indexed_writable: Option<JSClassSetIndexedWritableFn>,
        /// Patch 0054: non-enumerable property names callback for `Reflect.ownKeys` / `getOwnPropertyNames`.
        pub class_set_non_enumerable_property_names: Option<JSClassSetNonEnumerablePropertyNamesCallbackFn>,
        /// Patch 0056: thread-safe SharedArrayBuffer backing contents sharing.
        pub copy_shared_array_buffer_contents: Option<JSObjectCopySharedArrayBufferContentsFn>,
        pub release_shared_array_buffer_contents: Option<JSReleaseSharedArrayBufferContentsFn>,
        pub make_shared_array_buffer_with_contents: Option<JSObjectMakeSharedArrayBufferWithContentsFn>,
        /// Patch 0057: cross-origin WindowProxy delegation.
        pub set_cross_origin_global_proxy_delegate_callback:
            Option<JSContextGroupSetCrossOriginGlobalProxyDelegateCallbackFn>,
        pub set_global_may_be_cross_origin: Option<JSGlobalContextSetMayBeCrossOriginFn>,
        /// Patch 0059: API lock sessions, explicit microtask drain, value layout, and bulk SPIs.
        pub lock_session_begin: Option<JSLockSessionBeginFn>,
        pub lock_session_end: Option<JSLockSessionEndFn>,
        pub lock_session_begin_group: Option<JSLockSessionBeginGroupFn>,
        pub lock_session_end_group: Option<JSLockSessionEndGroupFn>,
        pub drain_microtasks: Option<JSContextGroupDrainMicrotasksFn>,
        pub get_value_layout: Option<JSGetValueLayoutFn>,
        pub copy_indexed_values: Option<JSObjectCopyIndexedValuesFn>,
        pub copy_own_enumerable_entries: Option<JSObjectCopyOwnEnumerableEntriesFn>,
        pub value_protect_many: Option<JSValueProtectManyFn>,
        pub value_unprotect_many: Option<JSValueUnprotectManyFn>,
        pub set_fast_getter: Option<JSObjectSetFastGetterFn>,
        pub set_constant_accessor: Option<JSObjectSetConstantAccessorFn>,
        pub set_lazy_constant_accessor: Option<JSObjectSetLazyConstantAccessorFn>,
        pub set_constant_accessor_initializer: Option<JSSetConstantAccessorInitializerFn>,
        pub clear_constant_accessors: Option<JSObjectClearConstantAccessorsFn>,
        pub throw_exception: Option<JSContextThrowExceptionFn>,
        pub class_set_indexed_callbacks: Option<JSClassSetIndexedCallbacksFn>,
        pub class_set_own_property_names: Option<JSClassSetOwnPropertyNamesFn>,
        pub make_function_with_data: Option<JSObjectMakeFunctionWithCallbackAndDataFn>,
        pub get_function_data: Option<JSObjectGetFunctionDataFn>,
        pub release_free_memory: Option<JSContextGroupReleaseFreeMemoryFn>,
        pub delete_all_code: Option<JSContextGroupDeleteAllCodeFn>,
        pub memory_usage_statistics: Option<JSGetMemoryUsageStatisticsFn>,
        pub set_decommit_replaces_pages: Option<JSSetDecommitReplacesPagesFn>,
        pub value_string_characters: Option<JSValueGetStringCharactersFn>,
        pub make_string_latin1: Option<JSValueMakeStringLatin1Fn>,
        pub make_string_utf16: Option<JSValueMakeStringUTF16Fn>,
        pub string_create_latin1: Option<JSStringCreateWithLatin1CharactersFn>,
        pub string_stored_characters: Option<JSStringGetStoredCharactersFn>,
        pub set_coverage_enabled: Option<JSContextGroupSetCoverageEnabledFn>,
        pub coverage_new_sources: Option<JSContextGroupCoverageNewSourcesFn>,
        pub take_coverage: Option<JSContextGroupTakeCoverageFn>,
        pub bytecode_cache_version: Option<JSBytecodeCacheVersionFn>,
        pub evaluate_script_cached: Option<JSEvaluateScriptCachedFn>,
        pub module_source_create_cached: Option<JSModuleSourceCreateCachedFn>,
        pub module_source_precompile_cached: Option<JSModuleSourcePrecompileCachedFn>,
        pub bytecode_cache_generate: Option<JSBytecodeCacheGenerateFn>,
        pub bytecode_cache_stats: Option<JSContextGroupGetBytecodeCacheStatsFn>,
    }

    impl Spi {
        /// Weak references (wrapper identity maps) need all three entry points.
        #[inline]
        pub const fn weak(&self) -> Option<(JSWeakCreateFn, JSWeakReleaseFn, JSWeakGetObjectFn)> {
            let (Some(create), Some(release), Some(get)) = (self.weak_create, self.weak_release, self.weak_get_object)
            else {
                return None;
            };
            Some((create, release, get))
        }

        /// Tracked wrappers (patch 0029), all or nothing.
        #[inline]
        pub const fn tracked(&self) -> Option<TrackedWrappers> {
            #[cfg(not(pyro_jsc_source))]
            {
                None
            }
            #[cfg(pyro_jsc_source)]
            {
                let (Some(make), Some(dead_counter), Some(take_dead), Some(take_all), Some(release)) = (
                    self.object_make_tracked_wrapper,
                    self.dead_tracked_wrapper_counter,
                    self.take_dead_tracked_wrappers,
                    self.take_all_tracked_wrappers,
                    self.release_tracked_wrappers,
                ) else {
                    return None;
                };
                Some(TrackedWrappers {
                    make,
                    dead_counter,
                    take_dead,
                    take_all,
                    release,
                })
            }
        }

        /// Strings to and from host characters without a `JSStringRef` in
        /// between (patch 0016), all or nothing. Its JavaScriptCore also makes
        /// `value_string_characters` safe anywhere: a flat string is read with
        /// no lock and no exception check, and a rope is resolved under the API
        /// lock, taken when the caller does not hold it; a failure there (out of
        /// memory) leaves no exception pending.
        #[inline]
        pub const fn direct_strings(&self) -> Option<DirectStrings> {
            #[cfg(not(pyro_jsc_source))]
            {
                None
            }
            #[cfg(pyro_jsc_source)]
            {
                let (Some(_), Some(make_latin1), Some(make_utf16), Some(create_latin1), Some(stored_characters)) = (
                    self.value_string_characters,
                    self.make_string_latin1,
                    self.make_string_utf16,
                    self.string_create_latin1,
                    self.string_stored_characters,
                ) else {
                    return None;
                };
                Some(DirectStrings {
                    make_latin1,
                    make_utf16,
                    create_latin1,
                    stored_characters,
                })
            }
        }

        /// Block coverage (patch 0019) needs all three entry points.
        #[inline]
        pub const fn coverage(
            &self,
        ) -> Option<(
            JSContextGroupSetCoverageEnabledFn,
            JSContextGroupCoverageNewSourcesFn,
            JSContextGroupTakeCoverageFn,
        )> {
            #[cfg(not(pyro_jsc_source))]
            {
                None
            }
            #[cfg(pyro_jsc_source)]
            {
                let (Some(set), Some(new_sources), Some(take)) =
                    (self.set_coverage_enabled, self.coverage_new_sources, self.take_coverage)
                else {
                    return None;
                };
                Some((set, new_sources, take))
            }
        }

        /// The bytecode cache (patch 0031), all or nothing.
        #[inline]
        pub const fn bytecode_cache(&self) -> Option<BytecodeCacheSpi> {
            #[cfg(not(pyro_jsc_source))]
            {
                None
            }
            #[cfg(pyro_jsc_source)]
            {
                let (Some(version), Some(evaluate), Some(module_source), Some(precompile), Some(generate), Some(stats)) = (
                    self.bytecode_cache_version,
                    self.evaluate_script_cached,
                    self.module_source_create_cached,
                    self.module_source_precompile_cached,
                    self.bytecode_cache_generate,
                    self.bytecode_cache_stats,
                ) else {
                    return None;
                };
                Some(BytecodeCacheSpi {
                    version,
                    evaluate,
                    module_source,
                    precompile,
                    generate,
                    stats,
                })
            }
        }

        /// fork() support needs all three entry points.
        #[inline]
        pub const fn fork(&self) -> Option<(JSPrepareForForkFn, JSDidForkFn, JSGlobalContextReseedRandomFn)> {
            #[cfg(not(pyro_jsc_source))]
            {
                None
            }
            #[cfg(pyro_jsc_source)]
            {
                let (Some(prepare), Some(did_fork), Some(reseed)) =
                    (self.prepare_for_fork, self.did_fork, self.reseed_random)
                else {
                    return None;
                };
                Some((prepare, did_fork, reseed))
            }
        }

        /// API lock session entry points (patch 0059).
        #[inline(always)]
        pub const fn lock_session(&self) -> Option<(JSLockSessionBeginFn, JSLockSessionEndFn)> {
            #[cfg(not(pyro_jsc_source))]
            {
                None
            }
            #[cfg(pyro_jsc_source)]
            {
                let (Some(begin), Some(end)) = (self.lock_session_begin, self.lock_session_end) else {
                    return None;
                };
                Some((begin, end))
            }
        }

        /// Group-level API lock session entry points (patch 0059).
        #[inline(always)]
        pub const fn lock_session_group(&self) -> Option<(JSLockSessionBeginGroupFn, JSLockSessionEndGroupFn)> {
            #[cfg(not(pyro_jsc_source))]
            {
                None
            }
            #[cfg(pyro_jsc_source)]
            {
                let (Some(begin), Some(end)) = (self.lock_session_begin_group, self.lock_session_end_group) else {
                    return None;
                };
                Some((begin, end))
            }
        }

        /// Bulk GC protect/unprotect entry points (patch 0059).
        #[inline(always)]
        pub const fn protect_many(&self) -> Option<(JSValueProtectManyFn, JSValueUnprotectManyFn)> {
            #[cfg(not(pyro_jsc_source))]
            {
                None
            }
            #[cfg(pyro_jsc_source)]
            {
                let (Some(protect), Some(unprotect)) = (self.value_protect_many, self.value_unprotect_many) else {
                    return None;
                };
                Some((protect, unprotect))
            }
        }
    }

    /// The entry points of [`Spi::direct_strings`].
    #[derive(Debug, Clone, Copy)]
    pub struct DirectStrings {
        pub make_latin1: JSValueMakeStringLatin1Fn,
        pub make_utf16: JSValueMakeStringUTF16Fn,
        pub create_latin1: JSStringCreateWithLatin1CharactersFn,
        pub stored_characters: JSStringGetStoredCharactersFn,
    }

    /// [`Spi::direct_strings`], resolved once per process: one load on the
    /// paths that make every string. Under `pyro_jsc_static`, all symbols are
    /// statically linked so this returns a compile-time constant; under the
    /// system framework (`not(pyro_jsc_source)`), patch 0016 is absent so this
    /// is a compile-time `None`.
    #[cfg(pyro_jsc_static)]
    #[inline(always)]
    pub const fn direct_strings() -> Option<&'static DirectStrings> {
        const DIRECT: Option<DirectStrings> = get().direct_strings();
        DIRECT.as_ref()
    }

    #[cfg(not(pyro_jsc_source))]
    #[inline(always)]
    pub const fn direct_strings() -> Option<&'static DirectStrings> {
        None
    }

    #[cfg(all(pyro_jsc_source, not(pyro_jsc_static)))]
    #[inline]
    pub fn direct_strings() -> Option<&'static DirectStrings> {
        static DIRECT: OnceLock<Option<DirectStrings>> = OnceLock::new();
        DIRECT.get_or_init(|| get().direct_strings()).as_ref()
    }

    #[cfg(not(pyro_jsc_static))]
    #[repr(C)]
    struct DlInfo {
        dli_fname: *const c_char,
        dli_fbase: *mut c_void,
        dli_sname: *const c_char,
        dli_saddr: *mut c_void,
    }

    #[cfg(not(pyro_jsc_static))]
    unsafe extern "C" {
        fn dladdr(addr: *const c_void, info: *mut DlInfo) -> c_int;
        fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
        fn dlclose(handle: *mut c_void) -> c_int;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }
    #[cfg(all(not(pyro_jsc_static), target_vendor = "apple"))]
    const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;
    #[cfg(all(not(pyro_jsc_static), not(target_vendor = "apple")))]
    const RTLD_DEFAULT: *mut c_void = std::ptr::null_mut();
    #[cfg(all(not(pyro_jsc_static), target_vendor = "apple"))]
    const RTLD_NOLOAD_LAZY: c_int = 0x10 | 0x1;
    #[cfg(all(not(pyro_jsc_static), not(target_vendor = "apple")))]
    const RTLD_NOLOAD_LAZY: c_int = 0x4 | 0x1;

    /// Returns a handle to the already-loaded JavaScriptCore image so `dlsym`
    /// searches only JavaScriptCore instead of scanning every loaded library
    /// in the process via `RTLD_DEFAULT`. Returns `(handle, should_close)`.
    #[cfg(not(pyro_jsc_static))]
    #[cold]
    fn jsc_dl_handle() -> (*mut c_void, bool) {
        let mut info = DlInfo {
            dli_fname: core::ptr::null(),
            dli_fbase: core::ptr::null_mut(),
            dli_sname: core::ptr::null(),
            dli_saddr: core::ptr::null_mut(),
        };
        let ok = unsafe { dladdr(JSContextGroupCreate as *const c_void, &mut info) };
        if ok != 0 && !info.dli_fname.is_null() {
            let handle = unsafe { dlopen(info.dli_fname, RTLD_NOLOAD_LAZY) };
            if !handle.is_null() {
                return (handle, true);
            }
        }
        (RTLD_DEFAULT, false)
    }

    // JavaScriptCore linked into the executable: the names are not in a
    // dynamic symbol table to look up, and the archive is this checkout's
    // patched build, so each entry point is referenced directly. One the
    // archive lacks fails the link instead of reporting `None` at run time.
    #[cfg(pyro_jsc_static)]
    macro_rules! resolve {
        ($handle:expr, $name:literal) => {{
            let _ = $handle;
            unsafe extern "C" {
                #[link_name = $name]
                fn entry();
            }
            // SAFETY: the address of the named function of the linked
            // archive, whose signature is declared by the target fn type.
            Some(unsafe { core::mem::transmute::<unsafe extern "C" fn(), _>(entry) })
        }};
    }

    #[cfg(not(pyro_jsc_static))]
    macro_rules! resolve {
        ($handle:expr, $name:literal) => {{
            // SAFETY: dlsym with the JavaScriptCore handle (or RTLD_DEFAULT)
            // and a NUL-terminated name; the result is either null or the
            // address of the named exported function, whose signature is
            // declared by the target fn type.
            let p = unsafe { dlsym($handle, concat!($name, "\0").as_ptr().cast()) };
            if p.is_null() {
                None
            } else {
                Some(unsafe { core::mem::transmute::<*mut c_void, _>(p) })
            }
        }};
    }

    // Symbols added exclusively by Pyro's WebKit patches (`webkit/patches/`):
    // under the unpatched system framework (`not(pyro_jsc_source)`), skip
    // `dlsym` entirely and evaluate directly to `None`.
    #[cfg(pyro_jsc_source)]
    macro_rules! resolve_patched {
        ($handle:expr, $name:literal) => {
            resolve!($handle, $name)
        };
    }

    #[cfg(not(pyro_jsc_source))]
    macro_rules! resolve_patched {
        ($handle:expr, $name:literal) => {{
            let _ = $handle;
            None
        }};
    }

    /// Resolves the SPI table once per process (or at compile time under
    /// `pyro_jsc_static` so LLVM can devirtualize calls and fold capability
    /// checks).
    #[cfg(pyro_jsc_static)]
    #[inline(always)]
    #[allow(clippy::missing_transmute_annotations)]
    pub const fn get() -> &'static Spi {
        const SPI: Spi = build_spi();
        &SPI
    }

    #[cfg(not(pyro_jsc_static))]
    #[inline]
    #[allow(clippy::missing_transmute_annotations)]
    pub fn get() -> &'static Spi {
        static SPI: OnceLock<Spi> = OnceLock::new();
        SPI.get_or_init(build_spi)
    }

    #[cfg(pyro_jsc_static)]
    const fn build_spi() -> Spi {
        build_spi_inner(core::ptr::null_mut())
    }

    #[cfg(not(pyro_jsc_static))]
    #[cold]
    #[inline(never)]
    fn build_spi() -> Spi {
        let (handle, should_close) = jsc_dl_handle();
        let spi = build_spi_inner(handle);
        if should_close {
            unsafe { dlclose(handle) };
        }
        spi
    }

    macro_rules! define_build_spi {
        ($($qual:tt)*) => {
            #[allow(clippy::missing_transmute_annotations, clippy::useless_transmute)]
            $($qual)* fn build_spi_inner(handle: *mut c_void) -> Spi {
                Spi {
            weak_create: resolve!(handle, "JSWeakCreate"),
            weak_create_kept_while: resolve_patched!(handle, "JSWeakCreateKeptWhile"),
            weak_release: resolve!(handle, "JSWeakRelease"),
            weak_release_many: resolve_patched!(handle, "JSWeakReleaseMany"),
            weak_get_object: resolve!(handle, "JSWeakGetObject"),
            wrapper_shape_create: resolve_patched!(handle, "JSWrapperShapeCreate"),
            wrapper_shape_release: resolve_patched!(handle, "JSWrapperShapeRelease"),
            object_make_wrapper: resolve_patched!(handle, "JSObjectMakeWrapper"),
            object_make_tracked_wrapper: resolve_patched!(handle, "JSObjectMakeTrackedWrapper"),
            dead_tracked_wrapper_counter: resolve_patched!(handle, "JSContextGroupDeadTrackedWrapperCounter"),
            take_dead_tracked_wrappers: resolve_patched!(handle, "JSContextGroupTakeDeadTrackedWrappers"),
            take_all_tracked_wrappers: resolve_patched!(handle, "JSContextGroupTakeAllTrackedWrappers"),
            release_tracked_wrappers: resolve_patched!(handle, "JSContextReleaseTrackedWrappers"),
            set_unhandled_rejection_callback: resolve!(handle, "JSGlobalContextSetUnhandledRejectionCallback"),
            set_execution_time_limit: resolve!(handle, "JSContextGroupSetExecutionTimeLimit"),
            clear_execution_time_limit: resolve!(handle, "JSContextGroupClearExecutionTimeLimit"),
            set_private_property: resolve!(handle, "JSObjectSetPrivateProperty"),
            get_private_property: resolve!(handle, "JSObjectGetPrivateProperty"),
            delete_private_property: resolve!(handle, "JSObjectDeletePrivateProperty"),
            report_extra_memory_cost: resolve!(handle, "JSReportExtraMemoryCost"),
            synchronous_gc_for_debugging: resolve!(handle, "JSSynchronousGarbageCollectForDebugging"),
            get_proxy_target: resolve!(handle, "JSObjectGetProxyTarget"),
            get_object_global_context: resolve!(handle, "JSObjectGetGlobalContext"),
            prepare_for_fork: resolve_patched!(handle, "JSPrepareForFork"),
            did_fork: resolve_patched!(handle, "JSDidFork"),
            reseed_random: resolve_patched!(handle, "JSGlobalContextReseedRandom"),
            complete_jit_plans: resolve_patched!(handle, "JSCompleteJITPlans"),
            prepare_time_zones: resolve_patched!(handle, "JSPrepareTimeZones"),
            set_time_zone: resolve_patched!(handle, "JSContextGroupSetTimeZone"),
            set_wrapper_property_added: resolve_patched!(handle, "JSSetWrapperPropertyAddedCallback"),
            install_named_properties: resolve_patched!(handle, "JSGlobalContextInstallNamedProperties"),
            #[cfg(any(pyro_jsc_named_properties_chain, not(pyro_jsc_static)))]
            set_named_properties_chain: resolve_patched!(handle, "JSGlobalContextSetNamedPropertiesChain"),
            #[cfg(not(any(pyro_jsc_named_properties_chain, not(pyro_jsc_static))))]
            set_named_properties_chain: None,
            #[cfg(any(pyro_jsc_immutable_prototype_wrappers, not(pyro_jsc_static)))]
            set_global_proxy_refuses_prevent_extensions: resolve_patched!(
                handle,
                "JSGlobalContextSetGlobalProxyRefusesPreventExtensions"
            ),
            #[cfg(not(any(pyro_jsc_immutable_prototype_wrappers, not(pyro_jsc_static))))]
            set_global_proxy_refuses_prevent_extensions: None,
            #[cfg(any(pyro_jsc_adopt_global_proxy, not(pyro_jsc_static)))]
            adopt_global_proxy: resolve_patched!(handle, "JSGlobalContextAdoptGlobalProxy"),
            #[cfg(not(any(pyro_jsc_adopt_global_proxy, not(pyro_jsc_static))))]
            adopt_global_proxy: None,
            add_impure_property: resolve_patched!(handle, "JSAddImpureProperty"),
            set_custom_accessor: resolve_patched!(handle, "JSObjectSetCustomAccessor"),
            #[cfg(any(pyro_jsc_custom_value, not(pyro_jsc_static)))]
            set_custom_value: resolve_patched!(handle, "JSObjectSetCustomValue"),
            #[cfg(not(any(pyro_jsc_custom_value, not(pyro_jsc_static))))]
            set_custom_value: None,
            #[cfg(any(pyro_jsc_compile_strings, not(pyro_jsc_static)))]
            set_compile_strings_callbacks: resolve_patched!(handle, "JSGlobalContextSetCompileStringsCallbacks"),
            #[cfg(not(any(pyro_jsc_compile_strings, not(pyro_jsc_static))))]
            set_compile_strings_callbacks: None,
            #[cfg(any(pyro_jsc_compile_strings, not(pyro_jsc_static)))]
            set_trusted_types_enforcement: resolve_patched!(handle, "JSGlobalContextSetTrustedTypesEnforcement"),
            #[cfg(not(any(pyro_jsc_compile_strings, not(pyro_jsc_static))))]
            set_trusted_types_enforcement: None,
            #[cfg(any(pyro_jsc_rejection_tracker, not(pyro_jsc_static)))]
            set_promise_rejection_tracker: resolve_patched!(handle, "JSGlobalContextSetPromiseRejectionTracker"),
            #[cfg(not(any(pyro_jsc_rejection_tracker, not(pyro_jsc_static))))]
            set_promise_rejection_tracker: None,
            #[cfg(any(pyro_jsc_deferred_work, not(pyro_jsc_static)))]
            set_deferred_work_callback: resolve_patched!(handle, "JSContextGroupSetDeferredWorkCallback"),
            #[cfg(not(any(pyro_jsc_deferred_work, not(pyro_jsc_static))))]
            set_deferred_work_callback: None,
            #[cfg(any(pyro_jsc_deferred_work, not(pyro_jsc_static)))]
            run_deferred_work: resolve_patched!(handle, "JSContextGroupRunDeferredWork"),
            #[cfg(not(any(pyro_jsc_deferred_work, not(pyro_jsc_static))))]
            run_deferred_work: None,
            #[cfg(any(pyro_jsc_refuse_delete, not(pyro_jsc_static)))]
            refuse_delete_property: resolve_patched!(handle, "JSObjectRefuseDeleteProperty"),
            refuse_private_elements: resolve_patched!(handle, "JSObjectRefusePrivateElements"),
            class_set_define_own_property: resolve_patched!(handle, "JSClassSetDefineOwnPropertyCallback"),
            class_set_indexed_writable: resolve_patched!(handle, "JSClassSetIndexedWritable"),
            class_set_non_enumerable_property_names: resolve_patched!(
                handle,
                "JSClassSetNonEnumerablePropertyNamesCallback"
            ),
            copy_shared_array_buffer_contents: resolve_patched!(handle, "JSObjectCopySharedArrayBufferContents"),
            release_shared_array_buffer_contents: resolve_patched!(handle, "JSReleaseSharedArrayBufferContents"),
            make_shared_array_buffer_with_contents: resolve_patched!(
                handle,
                "JSObjectMakeSharedArrayBufferWithContents"
            ),
            set_cross_origin_global_proxy_delegate_callback: resolve_patched!(
                handle,
                "JSContextGroupSetCrossOriginGlobalProxyDelegateCallback"
            ),
            set_global_may_be_cross_origin: resolve_patched!(handle, "JSGlobalContextSetMayBeCrossOrigin"),
            #[cfg(any(pyro_jsc_lock_sessions, not(pyro_jsc_static)))]
            lock_session_begin: resolve_patched!(handle, "JSLockSessionBegin"),
            #[cfg(not(any(pyro_jsc_lock_sessions, not(pyro_jsc_static))))]
            lock_session_begin: None,
            #[cfg(any(pyro_jsc_lock_sessions, not(pyro_jsc_static)))]
            lock_session_end: resolve_patched!(handle, "JSLockSessionEnd"),
            #[cfg(not(any(pyro_jsc_lock_sessions, not(pyro_jsc_static))))]
            lock_session_end: None,
            #[cfg(any(pyro_jsc_lock_sessions, not(pyro_jsc_static)))]
            lock_session_begin_group: resolve_patched!(handle, "JSLockSessionBeginGroup"),
            #[cfg(not(any(pyro_jsc_lock_sessions, not(pyro_jsc_static))))]
            lock_session_begin_group: None,
            #[cfg(any(pyro_jsc_lock_sessions, not(pyro_jsc_static)))]
            lock_session_end_group: resolve_patched!(handle, "JSLockSessionEndGroup"),
            #[cfg(not(any(pyro_jsc_lock_sessions, not(pyro_jsc_static))))]
            lock_session_end_group: None,
            #[cfg(any(pyro_jsc_lock_sessions, not(pyro_jsc_static)))]
            drain_microtasks: resolve_patched!(handle, "JSContextGroupDrainMicrotasks"),
            #[cfg(not(any(pyro_jsc_lock_sessions, not(pyro_jsc_static))))]
            drain_microtasks: None,
            #[cfg(any(pyro_jsc_lock_sessions, not(pyro_jsc_static)))]
            get_value_layout: resolve_patched!(handle, "JSGetValueLayout"),
            #[cfg(not(any(pyro_jsc_lock_sessions, not(pyro_jsc_static))))]
            get_value_layout: None,
            #[cfg(any(pyro_jsc_lock_sessions, not(pyro_jsc_static)))]
            copy_indexed_values: resolve_patched!(handle, "JSObjectCopyIndexedValues"),
            #[cfg(not(any(pyro_jsc_lock_sessions, not(pyro_jsc_static))))]
            copy_indexed_values: None,
            #[cfg(any(pyro_jsc_lock_sessions, not(pyro_jsc_static)))]
            copy_own_enumerable_entries: resolve_patched!(handle, "JSObjectCopyOwnEnumerableEntries"),
            #[cfg(not(any(pyro_jsc_lock_sessions, not(pyro_jsc_static))))]
            copy_own_enumerable_entries: None,
            #[cfg(any(pyro_jsc_lock_sessions, not(pyro_jsc_static)))]
            value_protect_many: resolve_patched!(handle, "JSValueProtectMany"),
            #[cfg(not(any(pyro_jsc_lock_sessions, not(pyro_jsc_static))))]
            value_protect_many: None,
            #[cfg(any(pyro_jsc_lock_sessions, not(pyro_jsc_static)))]
            value_unprotect_many: resolve_patched!(handle, "JSValueUnprotectMany"),
            #[cfg(not(any(pyro_jsc_lock_sessions, not(pyro_jsc_static))))]
            value_unprotect_many: None,
            #[cfg(not(any(pyro_jsc_refuse_delete, not(pyro_jsc_static))))]
            refuse_delete_property: None,
            set_fast_getter: resolve_patched!(handle, "JSObjectSetFastGetter"),
            set_constant_accessor: resolve_patched!(handle, "JSObjectSetConstantAccessor"),
            set_lazy_constant_accessor: resolve_patched!(handle, "JSObjectSetLazyConstantAccessor"),
            set_constant_accessor_initializer: resolve_patched!(handle, "JSSetConstantAccessorInitializer"),
            clear_constant_accessors: resolve_patched!(handle, "JSObjectClearConstantAccessors"),
            throw_exception: resolve_patched!(handle, "JSContextThrowException"),
            class_set_indexed_callbacks: resolve_patched!(handle, "JSClassSetIndexedCallbacks"),
            class_set_own_property_names: resolve_patched!(handle, "JSClassSetOwnPropertyNames"),
            make_function_with_data: resolve_patched!(handle, "JSObjectMakeFunctionWithCallbackAndData"),
            get_function_data: resolve_patched!(handle, "JSObjectGetFunctionData"),
            release_free_memory: resolve_patched!(handle, "JSContextGroupReleaseFreeMemory"),
            delete_all_code: resolve_patched!(handle, "JSContextGroupDeleteAllCode"),
            memory_usage_statistics: resolve!(handle, "JSGetMemoryUsageStatistics"),
            set_decommit_replaces_pages: resolve_patched!(handle, "JSSetDecommitReplacesPages"),
            value_string_characters: resolve_patched!(handle, "JSValueGetStringCharacters"),
            make_string_latin1: resolve_patched!(handle, "JSValueMakeStringLatin1"),
            make_string_utf16: resolve_patched!(handle, "JSValueMakeStringUTF16"),
            string_create_latin1: resolve_patched!(handle, "JSStringCreateWithLatin1Characters"),
            string_stored_characters: resolve_patched!(handle, "JSStringGetStoredCharacters"),
            set_coverage_enabled: resolve_patched!(handle, "JSContextGroupSetCoverageEnabled"),
            coverage_new_sources: resolve_patched!(handle, "JSContextGroupCoverageNewSources"),
            take_coverage: resolve_patched!(handle, "JSContextGroupTakeCoverage"),
            bytecode_cache_version: resolve_patched!(handle, "JSBytecodeCacheVersion"),
            evaluate_script_cached: resolve_patched!(handle, "JSEvaluateScriptCached"),
            module_source_create_cached: resolve_patched!(handle, "JSModuleSourceCreateCached"),
            module_source_precompile_cached: resolve_patched!(handle, "JSModuleSourcePrecompileCached"),
            bytecode_cache_generate: resolve_patched!(handle, "JSBytecodeCacheGenerate"),
            bytecode_cache_stats: resolve_patched!(handle, "JSContextGroupGetBytecodeCacheStats"),
                }
            }
        };
    }

    #[cfg(pyro_jsc_static)]
    define_build_spi!(const);
    #[cfg(not(pyro_jsc_static))]
    define_build_spi!();
}

/// RAII guard for an API lock session (patch 0059).
///
/// While alive, the current thread holds the VM's `JSLock`, so all nested
/// C-API calls that use `JSLockIfNeeded` (patches 0025 + 0060) execute with
/// zero lock/heap-access/microtask-drain round trips.
///
/// Releasing the outermost session unlocks the VM (which runs JSC's normal
/// microtask drain and `heap.releaseAccess()`). When the linked JSC does not
/// export `JSLockSessionBegin`/`JSLockSessionEnd` (e.g. system framework),
/// `LockSession::enter` is a safe no-op.
pub struct LockSession {
    ctx: JSContextRef,
    end: Option<spi::JSLockSessionEndFn>,
}

impl LockSession {
    /// Begins a lock session for `ctx`'s VM. Nested sessions are counted.
    ///
    /// # Safety
    /// `ctx` must be a valid, live `JSContextRef` for the entire lifetime of
    /// the returned `LockSession`, and the guard must be dropped on the same
    /// thread that created it.
    #[inline(always)]
    pub unsafe fn enter(ctx: JSContextRef) -> Self {
        if let Some((begin, end)) = spi::get().lock_session() {
            unsafe { begin(ctx) };
            Self { ctx, end: Some(end) }
        } else {
            Self { ctx, end: None }
        }
    }

    /// Returns `true` if this session actually holds the VM API lock.
    #[inline(always)]
    pub fn is_active(&self) -> bool {
        self.end.is_some()
    }
}

impl Drop for LockSession {
    #[inline(always)]
    fn drop(&mut self) {
        if let Some(end) = self.end {
            unsafe { end(self.ctx) };
        }
    }
}

/// Group-level RAII guard for an API lock session (patch 0059).
pub struct GroupLockSession {
    group: JSContextGroupRef,
    end: Option<spi::JSLockSessionEndGroupFn>,
}

impl GroupLockSession {
    /// Begins a lock session for `group`'s VM. Nested sessions are counted.
    ///
    /// # Safety
    /// `group` must be a valid, live `JSContextGroupRef` for the entire
    /// lifetime of the returned guard, and the guard must be dropped on the
    /// same thread that created it.
    #[inline(always)]
    pub unsafe fn enter(group: JSContextGroupRef) -> Self {
        if let Some((begin, end)) = spi::get().lock_session_group() {
            unsafe { begin(group) };
            Self { group, end: Some(end) }
        } else {
            Self { group, end: None }
        }
    }

    /// Returns `true` if this session actually holds the VM API lock.
    #[inline(always)]
    pub fn is_active(&self) -> bool {
        self.end.is_some()
    }
}

impl Drop for GroupLockSession {
    #[inline(always)]
    fn drop(&mut self) {
        if let Some(end) = self.end {
            unsafe { end(self.group) };
        }
    }
}

/// Inline 64-bit NaN-boxed `JSValue` ABI fast paths.
///
/// Call [`value::init`] once per process with a live `JSContextRef` to verify
/// the immediate encoding and query the cell `JSType` layout from
/// `JSGetValueLayout` (patch 0059). Before initialization (or on 32-bit
/// targets / mismatched ABIs), every helper transparently falls back to the
/// standard C API.
pub mod value {
    use super::*;
    use std::sync::atomic::{AtomicU8, Ordering};

    // 64-bit JSCJSValue NaN-boxing constants (JSCJSValue.h).
    pub const VALUE_NULL: usize = 0x2;
    pub const VALUE_FALSE: usize = 0x6;
    pub const VALUE_TRUE: usize = 0x7;
    pub const VALUE_UNDEFINED: usize = 0xa;
    pub const NUMBER_TAG: usize = 0xfffe_0000_0000_0000;
    pub const DOUBLE_ENCODE_OFFSET: u64 = 1u64 << 49;
    pub const NOT_CELL_MASK: usize = NUMBER_TAG | 0x2;
    pub const PURE_NAN_BITS: u64 = 0x7ff8_0000_0000_0000;

    // 0 = uninitialized, 1 = immediates verified, 2 = immediates + cell layout verified, 3 = unsupported
    static ABI_STATE: AtomicU8 = AtomicU8::new(0);
    static mut CELL_LAYOUT: spi::JSValueLayout = spi::JSValueLayout {
        cell_type_offset: 0,
        string_type: 0,
        symbol_type: 0,
        heap_big_int_type: 0,
        first_object_type: 0,
        last_object_type: 0,
    };

    #[inline(always)]
    pub fn immediates_verified() -> bool {
        let s = ABI_STATE.load(Ordering::Acquire);
        s == 1 || s == 2
    }

    #[inline(always)]
    pub fn cell_layout_verified() -> bool {
        ABI_STATE.load(Ordering::Acquire) == 2
    }

    /// Verifies the 64-bit NaN-boxing encoding against `ctx` and queries
    /// `JSGetValueLayout` if available. Safe to call multiple times.
    ///
    /// # Safety
    /// `ctx` must be a valid, live `JSContextRef`.
    pub unsafe fn init(ctx: JSContextRef) -> bool {
        let cur = ABI_STATE.load(Ordering::Acquire);
        if cur != 0 {
            return cur == 1 || cur == 2;
        }
        if !cfg!(target_pointer_width = "64") {
            ABI_STATE.store(3, Ordering::Release);
            return false;
        }
        let imm_ok = unsafe {
            JSValueMakeNull(ctx) as usize == VALUE_NULL
                && JSValueMakeUndefined(ctx) as usize == VALUE_UNDEFINED
                && JSValueMakeBoolean(ctx, true) as usize == VALUE_TRUE
                && JSValueMakeBoolean(ctx, false) as usize == VALUE_FALSE
                && [0i32, 1, -1, 2000, i32::MAX, i32::MIN]
                    .iter()
                    .all(|&i| JSValueMakeNumber(ctx, f64::from(i)) as usize == (NUMBER_TAG | (i as u32 as usize)))
                && [1.5f64, -0.0f64, -3.25f64, f64::INFINITY]
                    .iter()
                    .all(|&d| {
                        let expected = (d.to_bits().wrapping_add(DOUBLE_ENCODE_OFFSET)) as usize;
                        JSValueMakeNumber(ctx, d) as usize == expected
                    })
                && (JSValueMakeNumber(ctx, f64::NAN) as usize
                    == (PURE_NAN_BITS.wrapping_add(DOUBLE_ENCODE_OFFSET)) as usize)
        };
        if !imm_ok {
            ABI_STATE.store(3, Ordering::Release);
            return false;
        }
        if let Some(get_layout) = spi::get().get_value_layout {
            let mut layout = spi::JSValueLayout::default();
            unsafe { get_layout(&mut layout) };
            // Cross-check cell type byte on a real object and string.
            let obj = unsafe { JSObjectMake(ctx, core::ptr::null(), core::ptr::null_mut()) };
            let s_raw = unsafe { JSStringCreateWithUTF8CString(c"x".as_ptr()) };
            let str_val = unsafe { JSValueMakeString(ctx, s_raw) };
            unsafe { JSStringRelease(s_raw) };
            let obj_ty = unsafe { *(obj as *const u8).add(layout.cell_type_offset as usize) };
            let str_ty = unsafe { *(str_val as *const u8).add(layout.cell_type_offset as usize) };
            if str_ty == layout.string_type
                && obj_ty >= layout.first_object_type
                && obj_ty <= layout.last_object_type
            {
                unsafe { CELL_LAYOUT = layout };
                ABI_STATE.store(2, Ordering::Release);
                return true;
            }
        }
        ABI_STATE.store(1, Ordering::Release);
        true
    }

    #[inline(always)]
    pub fn make_undefined(ctx: JSContextRef) -> JSValueRef {
        if immediates_verified() {
            VALUE_UNDEFINED as JSValueRef
        } else {
            unsafe { JSValueMakeUndefined(ctx) }
        }
    }

    #[inline(always)]
    pub fn make_null(ctx: JSContextRef) -> JSValueRef {
        if immediates_verified() {
            VALUE_NULL as JSValueRef
        } else {
            unsafe { JSValueMakeNull(ctx) }
        }
    }

    #[inline(always)]
    pub fn make_boolean(ctx: JSContextRef, b: bool) -> JSValueRef {
        if immediates_verified() {
            (if b { VALUE_TRUE } else { VALUE_FALSE }) as JSValueRef
        } else {
            unsafe { JSValueMakeBoolean(ctx, b) }
        }
    }

    /// Encodes any `f64` (int32, finite double, -0.0, infinity, or purified NaN)
    /// into a `JSValueRef` without crossing FFI when the ABI is verified.
    #[inline(always)]
    pub fn make_number(ctx: JSContextRef, n: f64) -> JSValueRef {
        if immediates_verified() {
            let i = n as i32;
            if f64::from(i) == n && (i != 0 || n.is_sign_positive()) {
                return (NUMBER_TAG | (i as u32 as usize)) as JSValueRef;
            }
            let bits = if n.is_nan() { PURE_NAN_BITS } else { n.to_bits() };
            return (bits.wrapping_add(DOUBLE_ENCODE_OFFSET)) as usize as JSValueRef;
        }
        unsafe { JSValueMakeNumber(ctx, n) }
    }

    #[inline(always)]
    pub fn is_cell(raw: JSValueRef) -> bool {
        let bits = raw as usize;
        bits != 0 && (bits & NOT_CELL_MASK) == 0
    }

    #[inline(always)]
    pub fn is_undefined(ctx: JSContextRef, raw: JSValueRef) -> bool {
        if immediates_verified() {
            raw as usize == VALUE_UNDEFINED
        } else {
            unsafe { JSValueIsUndefined(ctx, raw) }
        }
    }

    #[inline(always)]
    pub fn is_null(ctx: JSContextRef, raw: JSValueRef) -> bool {
        if immediates_verified() {
            let bits = raw as usize;
            bits == VALUE_NULL || bits == 0
        } else {
            unsafe { JSValueIsNull(ctx, raw) }
        }
    }

    #[inline(always)]
    pub fn is_boolean(ctx: JSContextRef, raw: JSValueRef) -> bool {
        if immediates_verified() {
            (raw as usize & !1usize) == VALUE_FALSE
        } else {
            unsafe { JSValueIsBoolean(ctx, raw) }
        }
    }

    #[inline(always)]
    pub fn is_number(ctx: JSContextRef, raw: JSValueRef) -> bool {
        if immediates_verified() {
            (raw as usize & NUMBER_TAG) != 0
        } else {
            unsafe { JSValueIsNumber(ctx, raw) }
        }
    }

    /// Decodes a `JSValueRef` that is already a number (int32 or double) in ~1 ns.
    #[inline(always)]
    pub fn as_number_inline(raw: JSValueRef) -> Option<f64> {
        if !immediates_verified() {
            return None;
        }
        let bits = raw as usize;
        if (bits & NUMBER_TAG) == 0 {
            return None;
        }
        if (bits & NUMBER_TAG) == NUMBER_TAG {
            Some(f64::from(bits as i32))
        } else {
            Some(f64::from_bits((bits as u64).wrapping_sub(DOUBLE_ENCODE_OFFSET)))
        }
    }

    /// Fast `JSValueToNumber`: handles int32, double, boolean, null, and undefined
    /// inline without FFI; falls back to `JSValueToNumber` for strings/objects/symbols.
    ///
    /// # Safety
    /// `ctx` must be live and `raw` must be a valid `JSValueRef`.
    #[inline(always)]
    pub unsafe fn to_number(ctx: JSContextRef, raw: JSValueRef, exception: *mut JSValueRef) -> f64 {
        if immediates_verified() {
            let bits = raw as usize;
            if (bits & NUMBER_TAG) != 0 {
                if (bits & NUMBER_TAG) == NUMBER_TAG {
                    return f64::from(bits as i32);
                }
                return f64::from_bits((bits as u64).wrapping_sub(DOUBLE_ENCODE_OFFSET));
            }
            match bits {
                VALUE_NULL | VALUE_FALSE | 0 => return 0.0,
                VALUE_TRUE => return 1.0,
                VALUE_UNDEFINED => return f64::NAN,
                _ => {}
            }
        }
        unsafe { JSValueToNumber(ctx, raw, exception) }
    }

    /// Fast `JSValueToBoolean`: handles all non-cell immediates inline without FFI;
    /// falls back to `JSValueToBoolean` for cells (strings, BigInts, masquerading objects).
    ///
    /// # Safety
    /// `ctx` must be live and `raw` must be a valid `JSValueRef`.
    #[inline(always)]
    pub unsafe fn to_boolean(ctx: JSContextRef, raw: JSValueRef) -> bool {
        if immediates_verified() {
            let bits = raw as usize;
            if (bits & NOT_CELL_MASK) != 0 {
                if (bits & NUMBER_TAG) != 0 {
                    if (bits & NUMBER_TAG) == NUMBER_TAG {
                        return (bits as i32) != 0;
                    }
                    let d = f64::from_bits((bits as u64).wrapping_sub(DOUBLE_ENCODE_OFFSET));
                    return d != 0.0 && !d.is_nan();
                }
                return bits == VALUE_TRUE;
            }
            if bits == 0 {
                return false;
            }
        }
        unsafe { JSValueToBoolean(ctx, raw) }
    }

    /// Fast `JSValueGetType`: zero-FFI for immediates and (when `JSGetValueLayout`
    /// is verified) for all heap cells as well.
    ///
    /// # Safety
    /// `ctx` must be live and `raw` must be a valid `JSValueRef`.
    #[inline(always)]
    pub unsafe fn get_type(ctx: JSContextRef, raw: JSValueRef) -> JSType {
        if immediates_verified() {
            let bits = raw as usize;
            if (bits & NUMBER_TAG) != 0 {
                return kJSTypeNumber;
            }
            match bits {
                VALUE_UNDEFINED => return kJSTypeUndefined,
                VALUE_NULL | 0 => return kJSTypeNull,
                VALUE_FALSE | VALUE_TRUE => return kJSTypeBoolean,
                _ => {}
            }
            if cell_layout_verified() && (bits & NOT_CELL_MASK) == 0 {
                let layout = unsafe { CELL_LAYOUT };
                let cell_ty = unsafe { *(raw as *const u8).add(layout.cell_type_offset as usize) };
                if cell_ty == layout.string_type {
                    return kJSTypeString;
                }
                if cell_ty >= layout.first_object_type && cell_ty <= layout.last_object_type {
                    return kJSTypeObject;
                }
                if cell_ty == layout.symbol_type {
                    return kJSTypeSymbol;
                }
                if cell_ty == layout.heap_big_int_type {
                    return kJSTypeBigInt;
                }
            }
        }
        unsafe { JSValueGetType(ctx, raw) }
    }

    /// Fast `JSValueIsString` using cell layout when verified.
    ///
    /// # Safety
    /// `ctx` must be live and `raw` must be a valid `JSValueRef`.
    #[inline(always)]
    pub unsafe fn is_string(ctx: JSContextRef, raw: JSValueRef) -> bool {
        if cell_layout_verified() {
            if !is_cell(raw) {
                return false;
            }
            let layout = unsafe { CELL_LAYOUT };
            return unsafe { *(raw as *const u8).add(layout.cell_type_offset as usize) } == layout.string_type;
        }
        unsafe { JSValueIsString(ctx, raw) }
    }

    /// Fast `JSValueIsObject` using cell layout when verified.
    ///
    /// # Safety
    /// `ctx` must be live and `raw` must be a valid `JSValueRef`.
    #[inline(always)]
    pub unsafe fn is_object(ctx: JSContextRef, raw: JSValueRef) -> bool {
        if immediates_verified() {
            if !is_cell(raw) {
                return false;
            }
            if cell_layout_verified() {
                let layout = unsafe { CELL_LAYOUT };
                let ty = unsafe { *(raw as *const u8).add(layout.cell_type_offset as usize) };
                return ty >= layout.first_object_type && ty <= layout.last_object_type;
            }
        }
        unsafe { JSValueIsObject(ctx, raw) }
    }

    /// Fast `JSValueIsStrictEqual`: handles identical bit patterns (except NaN),
    /// numbers (including int32 vs double and -0.0 === +0.0), and distinct
    /// immediates inline without FFI.
    ///
    /// # Safety
    /// `ctx` must be live and `a`, `b` must be valid `JSValueRef`s.
    #[inline(always)]
    pub unsafe fn is_strict_equal(ctx: JSContextRef, a: JSValueRef, b: JSValueRef) -> bool {
        if immediates_verified() {
            let ab = a as usize;
            let bb = b as usize;
            if (ab & NUMBER_TAG) != 0 || (bb & NUMBER_TAG) != 0 {
                if let (Some(da), Some(db)) = (as_number_inline(a), as_number_inline(b)) {
                    return da == db;
                }
                return false;
            }
            if ab == bb {
                return true;
            }
            // If either is an immediate (non-cell) and bit patterns differ, not strictly equal.
            if (ab & NOT_CELL_MASK) != 0 || (bb & NOT_CELL_MASK) != 0 || ab == 0 || bb == 0 {
                return (ab == 0 && bb == VALUE_NULL) || (bb == 0 && ab == VALUE_NULL);
            }
            // Both are distinct cells: only strings and BigInts can be value-equal.
            if cell_layout_verified() {
                let layout = unsafe { CELL_LAYOUT };
                let aty = unsafe { *(a as *const u8).add(layout.cell_type_offset as usize) };
                let bty = unsafe { *(b as *const u8).add(layout.cell_type_offset as usize) };
                if aty != bty {
                    return false;
                }
                if aty != layout.string_type && aty != layout.heap_big_int_type {
                    return false;
                }
            }
        }
        unsafe { JSValueIsStrictEqual(ctx, a, b) }
    }
}

/// ES module loading through the Objective-C SPI shim (`shim/modules.m`).
pub mod modules {
    use super::*;

    pub type pyro_module_fetch_cb = unsafe extern "C" fn(
        userdata: *mut c_void,
        ctx: JSGlobalContextRef,
        identifier: JSStringRef,
        module_type: c_int,
        resolve: JSObjectRef,
        reject: JSObjectRef,
    );

    /// `module_type` values of [`pyro_module_fetch_cb`] and
    /// [`pyro_jsc_module_script_create`] (the request's `type` import attribute).
    pub const MODULE_TYPE_JAVASCRIPT: c_int = 0;
    pub const MODULE_TYPE_JSON: c_int = 1;
    pub const MODULE_TYPE_CSS: c_int = 2;
    pub const MODULE_TYPE_WEBASSEMBLY: c_int = 3;
    pub const MODULE_TYPE_TEXT: c_int = 4;

    /// The document base URL as an owned string, or null.
    pub type pyro_module_base_url_cb = unsafe extern "C" fn(ctx: JSGlobalContextRef) -> JSStringRef;

    /// Counters of a context group's precompiled modules
    /// ([`pyro_jsc_module_precompile_stats`]). A forked process starts from its
    /// parent's values.
    #[repr(C)]
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct ModulePrecompileStats {
        /// What [`pyro_jsc_module_precompile`] keeps: modules, the functions
        /// compiled with them, and the length of their sources.
        pub modules: usize,
        pub functions: usize,
        pub characters: usize,
        /// Module loads that found their source precompiled, and those that
        /// did not, since the group has had a precompiled module.
        pub record_hits: usize,
        pub record_misses: usize,
        /// Module evaluations that took their code from a precompiled module.
        pub code_hits: usize,
        /// Functions the group compiled to bytecode, those of
        /// [`pyro_jsc_module_precompile`] included.
        pub function_compiles: usize,
    }

    /// 1 when the module SPI is present (always check before other calls).
    ///
    /// # Safety
    /// Kept `unsafe` for signature compatibility with the underlying C shim.
    #[cfg(pyro_jsc_source)]
    #[inline(always)]
    pub const unsafe fn pyro_jsc_modules_available() -> c_int {
        1
    }

    /// 1 when the module SPI is present (always check before other calls).
    ///
    /// # Safety
    /// Kept `unsafe` for signature compatibility with the underlying C shim.
    #[cfg(not(pyro_jsc_source))]
    #[inline]
    pub unsafe fn pyro_jsc_modules_available() -> c_int {
        use std::sync::atomic::{AtomicU8, Ordering};
        static CACHED: AtomicU8 = AtomicU8::new(0);
        let v = CACHED.load(Ordering::Relaxed);
        if v != 0 {
            return (v - 1) as c_int;
        }
        #[cold]
        #[inline(never)]
        fn probe() -> c_int {
            unsafe extern "C" {
                #[link_name = "pyro_jsc_modules_available"]
                fn raw() -> c_int;
            }
            let r = unsafe { raw() };
            CACHED.store((r != 0) as u8 + 1, Ordering::Relaxed);
            r
        }
        probe()
    }

    /// 1 when `pyro_jsc_import_map_add` works (source-built JavaScriptCore).
    ///
    /// # Safety
    /// Kept `unsafe` for signature compatibility with the underlying C shim.
    #[inline(always)]
    pub const unsafe fn pyro_jsc_import_maps_available() -> c_int {
        if cfg!(pyro_jsc_source) { 1 } else { 0 }
    }

    /// 1 when fetch callbacks see the `type` import attribute and JSON
    /// and CSS module scripts can load (source-built JavaScriptCore).
    ///
    /// # Safety
    /// Kept `unsafe` for signature compatibility with the underlying C shim.
    #[inline(always)]
    pub const unsafe fn pyro_jsc_typed_modules_available() -> c_int {
        if cfg!(pyro_jsc_source) { 1 } else { 0 }
    }

    /// 1 when `pyro_jsc_module_load` and `pyro_jsc_module_link_evaluate`
    /// work (source-built JavaScriptCore with patch 0037).
    ///
    /// # Safety
    /// Kept `unsafe` for signature compatibility with the underlying C shim.
    #[inline(always)]
    pub const unsafe fn pyro_jsc_module_phases_available() -> c_int {
        if cfg!(pyro_jsc_module_phases) { 1 } else { 0 }
    }

    /// 1 when `pyro_jsc_module_precompile` works (source-built JavaScriptCore).
    ///
    /// # Safety
    /// Kept `unsafe` for signature compatibility with the underlying C shim.
    #[inline(always)]
    pub const unsafe fn pyro_jsc_module_precompile_available() -> c_int {
        if cfg!(pyro_jsc_source) { 1 } else { 0 }
    }

    unsafe extern "C" {
        pub fn pyro_jsc_module_loader_install(
            ctx: JSGlobalContextRef,
            cb: pyro_module_fetch_cb,
            base_url: pyro_module_base_url_cb,
            userdata: *mut c_void,
        ) -> *mut c_void;
        pub fn pyro_jsc_module_loader_release(handle: *mut c_void);
        /// Registers `id` as an inline module script's registry identity
        /// whose specifiers resolve against `base` (patch 0038); loading `id`
        /// keeps it as it is. 1 when registered, 0 without the patch.
        pub fn pyro_jsc_inline_module_base_set(
            ctx: JSGlobalContextRef,
            id: *const c_char,
            id_len: usize,
            base: *const c_char,
            base_len: usize,
        ) -> c_int;
        /// The referrer of the module fetch whose fetch callback is running
        /// (patch 0039): the referring module's registry key (an inline module
        /// script's identity included) or the `import()` caller's source URL,
        /// owned by the caller; null for a fetch without a referring script,
        /// outside a fetch callback, and without the patch.
        pub fn pyro_jsc_module_fetch_referrer(ctx: JSContextRef) -> JSStringRef;
        pub fn pyro_jsc_import_map_add(
            ctx: JSGlobalContextRef,
            src: *const c_char,
            src_len: usize,
            base: *const c_char,
            base_len: usize,
            messages: *mut JSStringRef,
        ) -> c_int;
        pub fn pyro_jsc_module_script_create(
            ctx: JSGlobalContextRef,
            src: *const c_char,
            src_len: usize,
            url: *const c_char,
            url_len: usize,
            module_type: c_int,
            error: *mut JSStringRef,
        ) -> JSValueRef;
        pub fn pyro_jsc_module_evaluate(
            ctx: JSGlobalContextRef,
            src: *const c_char,
            src_len: usize,
            url: *const c_char,
            url_len: usize,
            error: *mut JSStringRef,
        ) -> JSValueRef;
        /// Fetches the graph of the top-level module `url` (its source
        /// registered as for `pyro_jsc_module_evaluate`): a promise that
        /// fulfills once the graph is fetched and parsed and rejects with the
        /// failure, or null with an owned `*error`.
        pub fn pyro_jsc_module_load(
            ctx: JSGlobalContextRef,
            url: *const c_char,
            url_len: usize,
            error: *mut JSStringRef,
        ) -> JSValueRef;
        /// Links and evaluates the graph `pyro_jsc_module_load` fetched: the
        /// evaluation promise, or null with `*exception` the link error.
        pub fn pyro_jsc_module_link_evaluate(
            ctx: JSGlobalContextRef,
            url: *const c_char,
            url_len: usize,
            exception: *mut JSValueRef,
        ) -> JSValueRef;
        /// Parses and compiles, ahead of its first load, the JavaScript module
        /// source that `pyro_jsc_module_script_create` makes for the same `src`
        /// and `url` (the code of every function in it too when `functions`
        /// is not 0), and keeps it for the lifetime of the context's group.
        /// A load of the same text from a URL of the same host, in any
        /// context of the group or of a process forked from this one, then
        /// parses and compiles nothing. Runs nothing of the module. Returns 1
        /// when the module is kept, 0 for a source that does not parse.
        pub fn pyro_jsc_module_precompile(
            ctx: JSGlobalContextRef,
            src: *const c_char,
            src_len: usize,
            url: *const c_char,
            url_len: usize,
            functions: c_int,
        ) -> c_int;
        /// All zero without `pyro_jsc_module_precompile_available`.
        pub fn pyro_jsc_module_precompile_stats(group: JSContextGroupRef, stats: *mut ModulePrecompileStats);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn evaluates_script_in_system_jsc() {
        unsafe {
            let group = JSContextGroupCreate();
            let ctx = JSGlobalContextCreateInGroup(group, core::ptr::null());
            let src = CString::new("[1,2,3].map(x => x * 2).join(',')").unwrap();
            let script = JSStringCreateWithUTF8CString(src.as_ptr());
            let mut exc: JSValueRef = core::ptr::null();
            let v = JSEvaluateScript(ctx, script, core::ptr::null_mut(), core::ptr::null(), 1, &mut exc);
            JSStringRelease(script);
            assert!(exc.is_null());
            let s = JSValueToStringCopy(ctx, v, core::ptr::null_mut());
            let mut buf = vec![0u8; JSStringGetMaximumUTF8CStringSize(s)];
            let n = JSStringGetUTF8CString(s, buf.as_mut_ptr().cast(), buf.len());
            JSStringRelease(s);
            assert_eq!(&buf[..n - 1], b"2,4,6");
            JSGlobalContextRelease(ctx);
            JSContextGroupRelease(group);
        }
    }

    #[test]
    fn spi_weak_reference_roundtrip() {
        unsafe {
            let group = JSContextGroupCreate();
            let ctx = JSGlobalContextCreateInGroup(group, core::ptr::null());
            let obj = JSObjectMake(ctx, core::ptr::null(), core::ptr::null_mut());
            let (create, release, get) = spi::get().weak().expect("JSWeak SPI");
            let weak = create(group, obj);
            assert_eq!(get(weak), obj);
            release(group, weak);
            JSGlobalContextRelease(ctx);
            JSContextGroupRelease(group);
        }
    }

    #[test]
    fn spi_and_module_capabilities_are_consistent() {
        let s = spi::get();
        assert!(s.weak().is_some());
        assert!(s.set_private_property.is_some());
        assert!(s.get_private_property.is_some());
        assert!(s.delete_private_property.is_some());
        assert!(s.set_execution_time_limit.is_some());
        assert!(s.clear_execution_time_limit.is_some());
        assert!(s.get_proxy_target.is_some());
        assert!(s.get_object_global_context.is_some());
        if !SOURCE_BUILD {
            assert!(spi::direct_strings().is_none());
            assert!(s.direct_strings().is_none());
            assert!(s.tracked().is_none());
            assert!(s.coverage().is_none());
            assert!(s.bytecode_cache().is_none());
            assert!(s.fork().is_none());
            assert!(s.lock_session().is_none());
            assert!(s.lock_session_group().is_none());
            assert!(s.protect_many().is_none());
        }
        unsafe {
            let a = modules::pyro_jsc_modules_available();
            let b = modules::pyro_jsc_modules_available();
            assert_eq!(a, b);
            assert_eq!(modules::pyro_jsc_import_maps_available() == 1, SOURCE_BUILD);
            assert_eq!(modules::pyro_jsc_typed_modules_available() == 1, SOURCE_BUILD);
            assert_eq!(modules::pyro_jsc_module_precompile_available() == 1, SOURCE_BUILD);
        }
    }

    #[test]
    fn lock_session_and_microtask_drain() {
        unsafe {
            let group = JSContextGroupCreate();
            let ctx = JSGlobalContextCreateInGroup(group, core::ptr::null());
            let mut exc: JSValueRef = core::ptr::null();
            {
                let session = LockSession::enter(ctx);
                if session.is_active() {
                    // Schedule a microtask inside the session; it must not run until drain or session end.
                    let src = CString::new("globalThis.ran = 0; Promise.resolve().then(() => { globalThis.ran = 1; }); globalThis.ran").unwrap();
                    let s = JSStringCreateWithUTF8CString(src.as_ptr());
                    let v = JSEvaluateScript(ctx, s, core::ptr::null_mut(), core::ptr::null(), 1, &mut exc);
                    JSStringRelease(s);
                    assert!(exc.is_null());
                    assert_eq!(JSValueToNumber(ctx, v, &mut exc), 0.0);

                    // Explicit drain runs microtasks while session is still held.
                    (spi::get().drain_microtasks.unwrap())(group);
                    let src2 = CString::new("globalThis.ran").unwrap();
                    let s2 = JSStringCreateWithUTF8CString(src2.as_ptr());
                    let v2 = JSEvaluateScript(ctx, s2, core::ptr::null_mut(), core::ptr::null(), 1, &mut exc);
                    JSStringRelease(s2);
                    assert!(exc.is_null());
                    assert_eq!(JSValueToNumber(ctx, v2, &mut exc), 1.0);
                }
            }
            // Also verify GroupLockSession nesting.
            {
                let _g1 = GroupLockSession::enter(group);
                let _g2 = GroupLockSession::enter(group);
                let _s1 = LockSession::enter(ctx);
                let obj = JSObjectMake(ctx, core::ptr::null(), core::ptr::null_mut());
                assert!(!obj.is_null());
            }
            JSGlobalContextRelease(ctx);
            JSContextGroupRelease(group);
        }
    }

    #[test]
    fn inline_value_abi_matches_c_api() {
        unsafe {
            let group = JSContextGroupCreate();
            let ctx = JSGlobalContextCreateInGroup(group, core::ptr::null());
            assert!(value::init(ctx));

            let u = value::make_undefined(ctx);
            let n = value::make_null(ctx);
            let t = value::make_boolean(ctx, true);
            let f = value::make_boolean(ctx, false);
            let i0 = value::make_number(ctx, 0.0);
            let i42 = value::make_number(ctx, 42.0);
            let imin = value::make_number(ctx, f64::from(i32::MIN));
            let d = value::make_number(ctx, 3.14159);
            let neg0 = value::make_number(ctx, -0.0);
            let nan = value::make_number(ctx, f64::NAN);
            let obj = JSObjectMake(ctx, core::ptr::null(), core::ptr::null_mut()) as JSValueRef;
            let raw_s = JSStringCreateWithUTF8CString(c"hello".as_ptr());
            let str_v = JSValueMakeString(ctx, raw_s);
            let str_v2 = JSValueMakeString(ctx, raw_s);
            JSStringRelease(raw_s);

            for v in [u, n, t, f, i0, i42, imin, d, neg0, nan, obj, str_v] {
                assert_eq!(value::get_type(ctx, v), JSValueGetType(ctx, v));
                assert_eq!(value::is_undefined(ctx, v), JSValueIsUndefined(ctx, v));
                assert_eq!(value::is_null(ctx, v), JSValueIsNull(ctx, v));
                assert_eq!(value::is_boolean(ctx, v), JSValueIsBoolean(ctx, v));
                assert_eq!(value::is_number(ctx, v), JSValueIsNumber(ctx, v));
                assert_eq!(value::is_string(ctx, v), JSValueIsString(ctx, v));
                assert_eq!(value::is_object(ctx, v), JSValueIsObject(ctx, v));
                assert_eq!(value::to_boolean(ctx, v), JSValueToBoolean(ctx, v));

                let mut e1 = core::ptr::null();
                let mut e2 = core::ptr::null();
                let n1 = value::to_number(ctx, v, &mut e1);
                let n2 = JSValueToNumber(ctx, v, &mut e2);
                assert_eq!(e1.is_null(), e2.is_null());
                if n2.is_nan() {
                    assert!(n1.is_nan());
                } else {
                    assert_eq!(n1.to_bits(), n2.to_bits());
                }
            }

            assert!(value::is_strict_equal(ctx, i0, neg0));
            assert!(!value::is_strict_equal(ctx, nan, nan));
            assert!(value::is_strict_equal(ctx, str_v, str_v2));
            assert!(!value::is_strict_equal(ctx, obj, str_v));
            assert!(value::is_strict_equal(ctx, obj, obj));

            JSGlobalContextRelease(ctx);
            JSContextGroupRelease(group);
        }
    }

    #[test]
    fn bulk_spis_match_element_loops() {
        unsafe {
            let group = JSContextGroupCreate();
            let ctx = JSGlobalContextCreateInGroup(group, core::ptr::null());
            let mut exc: JSValueRef = core::ptr::null();

            // 1. copy_indexed_values (int32, double, contiguous, and sparse fallback)
            if let Some(copy_idx) = spi::get().copy_indexed_values {
                for expr in [
                    "[10, 20, 30, 40, 50]",
                    "[1.5, 2.5, 3.5, 4.5]",
                    "['a', 'b', {c: 3}, null]",
                    "(() => { const a = [1, , 3]; return a; })()",
                ] {
                    let s = JSStringCreateWithUTF8CString(CString::new(expr).unwrap().as_ptr());
                    let arr = JSEvaluateScript(ctx, s, core::ptr::null_mut(), core::ptr::null(), 1, &mut exc) as JSObjectRef;
                    JSStringRelease(s);
                    assert!(exc.is_null());
                    let mut buf = [core::ptr::null(); 3];
                    let n = copy_idx(ctx, arr, 0, 3, buf.as_mut_ptr(), &mut exc);
                    assert_eq!(n, 3);
                    assert!(exc.is_null());
                    for (i, &got) in buf.iter().enumerate() {
                        let expected = JSObjectGetPropertyAtIndex(ctx, arr, i as u32, &mut exc);
                        assert!(JSValueIsStrictEqual(ctx, got, expected));
                    }
                }
            }

            // 2. copy_own_enumerable_entries
            if let Some(copy_ent) = spi::get().copy_own_enumerable_entries {
                let s = JSStringCreateWithUTF8CString(c"({a: 1, b: 2.5, c: 'hi'})".as_ptr());
                let obj = JSEvaluateScript(ctx, s, core::ptr::null_mut(), core::ptr::null(), 1, &mut exc) as JSObjectRef;
                JSStringRelease(s);
                assert!(exc.is_null());
                let total = copy_ent(ctx, obj, core::ptr::null_mut(), core::ptr::null_mut(), 0, &mut exc);
                assert_eq!(total, 3);
                let mut keys = [core::ptr::null(); 3];
                let mut vals = [core::ptr::null(); 3];
                let got = copy_ent(ctx, obj, keys.as_mut_ptr(), vals.as_mut_ptr(), 3, &mut exc);
                assert_eq!(got, 3);
                assert!(exc.is_null());
                for i in 0..3 {
                    let expected = JSObjectGetProperty(ctx, obj, keys[i], &mut exc);
                    assert!(JSValueIsStrictEqual(ctx, vals[i], expected));
                    JSStringRelease(keys[i]);
                }
            }

            // 3. protect_many / unprotect_many
            if let Some((prot, unprot)) = spi::get().protect_many() {
                let vals: Vec<JSValueRef> = (0..16)
                    .map(|_| JSObjectMake(ctx, core::ptr::null(), core::ptr::null_mut()) as JSValueRef)
                    .collect();
                prot(ctx, vals.as_ptr(), vals.len());
                unprot(ctx, vals.as_ptr(), vals.len());
            }

            JSGlobalContextRelease(ctx);
            JSContextGroupRelease(group);
        }
    }
}

/// Objective-C autorelease boundaries for native threads entering JavaScriptCore.
#[cfg(target_os = "macos")]
pub mod autorelease {
    use std::os::raw::c_void;

    #[link(name = "objc")]
    unsafe extern "C" {
        /// Push a pool on this thread. Pop it in LIFO order before thread exit.
        pub fn objc_autoreleasePoolPush() -> *mut c_void;
        /// Drain a pool created on the same thread with no younger live pools.
        pub fn objc_autoreleasePoolPop(pool: *mut c_void);
    }
}

/// Foundation class initialization needed before a macOS process first forks.
#[cfg(target_os = "macos")]
pub mod foundation {
    unsafe extern "C" {
        /// Materializes and validates NSNumber's boolean/integer/floating class
        /// clusters in an autorelease pool. Call in the parent before its first
        /// fork; returns 1 when the number values round-trip correctly.
        pub fn pyro_foundation_initialize_numbers() -> std::os::raw::c_int;
    }
}
