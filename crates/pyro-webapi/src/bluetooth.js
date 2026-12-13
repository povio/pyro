// Web Bluetooth WebIDL surface and `BluetoothUUID` registry for one window realm.
// Converted module: takes all language globals and prototype methods from `I` (install.js `intrinsics`).
((N, I) => {
  'use strict';
  const {
    apply, TypeError: TypeErrorC, Number: NumberC, String: StringC, ArrayBuffer: ArrayBufferC,
    DataView: DataViewC, Uint8Array: Uint8ArrayC, Promise: PromiseC, Map: MapC, isFinite: isFiniteC,
    mathTrunc, domException, defineProperty, getOwnPropertyDescriptor: ownDescriptor,
    getOwnPropertyNames, keys: objectKeys, append, freeze, create, setPrototypeOf, isArray, isView,
    abLength, abSlice, viewBuffer, viewOffset, viewLength, dvBuffer, dvOffset, dvLength,
    strCharCodeAt, strSlice, strToLowerCase, promiseResolve, promiseReject,
    newWeakMap, weakMapGet, weakMapSet, weakMapHas, newWeakRef, weakRefDeref,
    jsonParse, jsonStringify, symbolIterator, symbolToStringTag,
    Event: EventC, EventTarget: EventTargetC, dispatchEvent,
  } = I;

  const isObj = (v) => v !== null && (typeof v === 'object' || typeof v === 'function');
  const illegal = (name) => new TypeErrorC(`Failed to construct '${name}': Illegal constructor`);
  const invocation = (what, cls) => new TypeErrorC(`Failed to execute '${what}' on '${cls}': Illegal invocation`);
  const security = (msg) => domException('SecurityError', msg);
  const notFound = (msg) => domException('NotFoundError', msg);
  const notSupported = (msg) => domException('NotSupportedError', msg);
  const run = (f) => {
    try {
      return promiseResolve(f());
    } catch (e) {
      return promiseReject(e);
    }
  };
  const idl = (cls, tag) => {
    const names = getOwnPropertyNames(cls.prototype);
    for (let i = 0; i < names.length; i++) {
      const k = names[i];
      if (k === 'constructor') continue;
      const d = ownDescriptor(cls.prototype, k);
      d.enumerable = true;
      defineProperty(cls.prototype, k, d);
    }
    defineProperty(cls.prototype, symbolToStringTag, { value: tag, configurable: true });
  };
  const staticIdl = (cls, names) => {
    for (let i = 0; i < names.length; i++) {
      const k = names[i];
      const d = ownDescriptor(cls, k);
      d.enumerable = true;
      defineProperty(cls, k, d);
    }
  };
  const handlerState = newWeakMap();
  const handler = (cls, type, check) => {
    const get = function () {
      check(this);
      const h = weakMapGet(handlerState, this);
      return (h && h[type] && h[type].cb) || null;
    };
    const set = function (f) {
      check(this);
      let all = weakMapGet(handlerState, this);
      if (!all) {
        all = { __proto__: null };
        weakMapSet(handlerState, this, all);
      }
      const rec = all[type] || (all[type] = { cb: null, added: false });
      rec.cb = typeof f === 'function' || (f !== null && typeof f === 'object') ? f : null;
      if (rec.cb && !rec.added) {
        rec.added = true;
        const self = this;
        this.addEventListener(type, function (e) {
          const cb = rec.cb;
          if (typeof cb === 'function') return apply(cb, self, [e]);
          return undefined;
        });
      }
    };
    defineProperty(get, 'name', { value: 'get on' + type, configurable: true });
    defineProperty(set, 'name', { value: 'set on' + type, configurable: true });
    defineProperty(cls.prototype, 'on' + type, {
      configurable: true,
      enumerable: true,
      get,
      set,
    });
  };
  const token = freeze({ __proto__: null });
  const BRAND = newWeakMap();
  const brandOf = (self, cls, what) => {
    const s = weakMapGet(BRAND, self);
    if (!s || s.__cls !== cls) throw invocation(what, cls);
    return s;
  };
  const mapEntries = MapC.prototype.entries;
  const mapKeys = MapC.prototype.keys;
  const mapValues = MapC.prototype.values;
  const mapGet = MapC.prototype.get;
  const mapHas = MapC.prototype.has;
  const mapSet = MapC.prototype.set;
  const mapDelete = MapC.prototype.delete;
  const mapClear = MapC.prototype.clear;
  const mapForEach = MapC.prototype.forEach;
  const mapSize = ownDescriptor(MapC.prototype, 'size').get;

  // ---- BluetoothUUID --------------------------------------------------------------------------
  const BASE_SUFFIX = '-0000-1000-8000-00805f9b34fb';
  const SERVICES = {
    __proto__: null,
    generic_access: 0x1800, generic_attribute: 0x1801, immediate_alert: 0x1802, link_loss: 0x1803,
    tx_power: 0x1804, current_time: 0x1805, reference_time_update: 0x1806, next_dst_change: 0x1807,
    glucose: 0x1808, health_thermometer: 0x1809, device_information: 0x180a, heart_rate: 0x180d,
    phone_alert_status: 0x180e, battery_service: 0x180f, blood_pressure: 0x1810, alert_notification: 0x1811,
    human_interface_device: 0x1812, scan_parameters: 0x1813, running_speed_and_cadence: 0x1814,
    automation_io: 0x1815, cycling_speed_and_cadence: 0x1816, cycling_power: 0x1818,
    location_and_navigation: 0x1819, environmental_sensing: 0x181a, body_composition: 0x181b,
    user_data: 0x181c, weight_scale: 0x181d, bond_management: 0x181e,
    continuous_glucose_monitoring: 0x181f, internet_protocol_support: 0x1820, indoor_positioning: 0x1821,
    pulse_oximeter: 0x1822, http_proxy: 0x1823, transport_discovery: 0x1824, object_transfer: 0x1825,
    fitness_machine: 0x1826, mesh_provisioning: 0x1827, mesh_proxy: 0x1828,
    reconnection_configuration: 0x1829, insulin_delivery: 0x183a, binary_sensor: 0x183b,
    emergency_configuration: 0x183c, physical_activity_monitor: 0x183e,
  };
  const CHARACTERISTICS = {
    __proto__: null,
    'gap.device_name': 0x2a00, 'gap.appearance': 0x2a01, 'gap.peripheral_privacy_flag': 0x2a02,
    'gap.reconnection_address': 0x2a03, 'gap.peripheral_preferred_connection_parameters': 0x2a04,
    'gatt.service_changed': 0x2a05, alert_level: 0x2a06, tx_power_level: 0x2a07, date_time: 0x2a08,
    day_of_week: 0x2a09, day_date_time: 0x2a0a, exact_time_256: 0x2a0c, dst_offset: 0x2a0d,
    time_zone: 0x2a0e, local_time_information: 0x2a0f, time_with_dst: 0x2a11, time_accuracy: 0x2a12,
    time_source: 0x2a13, reference_time_information: 0x2a14, time_update_control_point: 0x2a16,
    time_update_state: 0x2a17, glucose_measurement: 0x2a18, battery_level: 0x2a19,
    temperature_measurement: 0x2a1c, temperature_type: 0x2a1d, intermediate_temperature: 0x2a1e,
    measurement_interval: 0x2a21, boot_keyboard_input_report: 0x2a22, system_id: 0x2a23,
    model_number_string: 0x2a24, serial_number_string: 0x2a25, firmware_revision_string: 0x2a26,
    hardware_revision_string: 0x2a27, software_revision_string: 0x2a28, manufacturer_name_string: 0x2a29,
    'ieee_11073-20601_regulatory_certification_data_list': 0x2a2a, current_time: 0x2a2b,
    scan_refresh: 0x2a31, boot_keyboard_output_report: 0x2a32, boot_mouse_input_report: 0x2a33,
    glucose_measurement_context: 0x2a34, blood_pressure_measurement: 0x2a35,
    intermediate_cuff_pressure: 0x2a36, heart_rate_measurement: 0x2a37, body_sensor_location: 0x2a38,
    heart_rate_control_point: 0x2a39, alert_status: 0x2a3f, ringer_control_point: 0x2a40,
    ringer_setting: 0x2a41, alert_category_id_bit_mask: 0x2a42, alert_category_id: 0x2a43,
    alert_notification_control_point: 0x2a44, unread_alert_status: 0x2a45, new_alert: 0x2a46,
    supported_new_alert_category: 0x2a47, supported_unread_alert_category: 0x2a48,
    blood_pressure_feature: 0x2a49, hid_information: 0x2a4a, report_map: 0x2a4b,
    hid_control_point: 0x2a4c, report: 0x2a4d, protocol_mode: 0x2a4e, scan_interval_window: 0x2a4f,
    pnp_id: 0x2a50, glucose_feature: 0x2a51, record_access_control_point: 0x2a52,
    rsc_measurement: 0x2a53, rsc_feature: 0x2a54, sc_control_point: 0x2a55, csc_measurement: 0x2a5b,
    csc_feature: 0x2a5c, sensor_location: 0x2a5d, plx_spot_check_measurement: 0x2a5e,
    plx_continuous_measurement: 0x2a5f, plx_features: 0x2a60, cycling_power_measurement: 0x2a63,
    cycling_power_vector: 0x2a64, cycling_power_feature: 0x2a65, cycling_power_control_point: 0x2a66,
    location_and_speed: 0x2a67, navigation: 0x2a68, position_quality: 0x2a69, ln_feature: 0x2a6a,
    ln_control_point: 0x2a6b, elevation: 0x2a6c, pressure: 0x2a6d, temperature: 0x2a6e,
    humidity: 0x2a6f, true_wind_speed: 0x2a70, true_wind_direction: 0x2a71,
    apparent_wind_speed: 0x2a72, apparent_wind_direction: 0x2a73, gust_factor: 0x2a74,
    pollen_concentration: 0x2a75, uv_index: 0x2a76, irradiance: 0x2a77, rainfall: 0x2a78,
    wind_chill: 0x2a79, heat_index: 0x2a7a, dew_point: 0x2a7b, descriptor_value_changed: 0x2a7d,
    aerobic_heart_rate_lower_limit: 0x2a7e, aerobic_heart_rate_upper_limit: 0x2a7f,
    aerobic_threshold: 0x2a80, age: 0x2a81, anaerobic_heart_rate_lower_limit: 0x2a82,
    anaerobic_heart_rate_upper_limit: 0x2a83, anaerobic_threshold: 0x2a84, date_of_birth: 0x2a85,
    date_of_threshold_assessment: 0x2a86, email_address: 0x2a87,
    fat_burn_heart_rate_lower_limit: 0x2a88, fat_burn_heart_rate_upper_limit: 0x2a89,
    first_name: 0x2a8a, five_zone_heart_rate_limits: 0x2a8b, gender: 0x2a8c,
    heart_rate_max: 0x2a8d, height: 0x2a8e, hip_circumference: 0x2a8f, last_name: 0x2a90,
    maximum_recommended_heart_rate: 0x2a91, resting_heart_rate: 0x2a92,
    sport_type_for_aerobic_and_anaerobic_thresholds: 0x2a93, three_zone_heart_rate_limits: 0x2a94,
    two_zone_heart_rate_limits: 0x2a95, vo2_max: 0x2a96, waist_circumference: 0x2a97,
    weight: 0x2a98, database_change_increment: 0x2a99, user_index: 0x2a9a,
    body_composition_feature: 0x2a9b, body_composition_measurement: 0x2a9c,
    weight_measurement: 0x2a9d, weight_scale_feature: 0x2a9e, user_control_point: 0x2a9f,
    magnetic_flux_density_2d: 0x2aa0, magnetic_flux_density_3d: 0x2aa1, language: 0x2aa2,
    barometric_pressure_trend: 0x2aa3, bond_management_control_point: 0x2aa4,
    bond_management_feature: 0x2aa5, 'gap.central_address_resolution': 0x2aa6,
    cgm_measurement: 0x2aa7, cgm_feature: 0x2aa8, cgm_status: 0x2aa9, cgm_session_start_time: 0x2aaa,
    cgm_session_run_time: 0x2aab, cgm_specific_ops_control_point: 0x2aac,
    indoor_positioning_configuration: 0x2aad, latitude: 0x2aae, longitude: 0x2aaf,
    local_north_coordinate: 0x2ab0, local_east_coordinate: 0x2ab1, floor_number: 0x2ab2,
    altitude: 0x2ab3, uncertainty: 0x2ab4, location_name: 0x2ab5, uri: 0x2ab6, http_headers: 0x2ab7,
    http_status_code: 0x2ab8, http_entity_body: 0x2ab9, http_control_point: 0x2aba,
    https_security: 0x2abb, tds_control_point: 0x2abc, ots_feature: 0x2abd, object_name: 0x2abe,
    object_type: 0x2abf, object_size: 0x2ac0, object_first_created: 0x2ac1,
    object_last_modified: 0x2ac2, object_id: 0x2ac3, object_properties: 0x2ac4,
    object_action_control_point: 0x2ac5, object_list_control_point: 0x2ac6,
    object_list_filter: 0x2ac7, object_changed: 0x2ac8, 'gap.resolvable_private_address_only': 0x2ac9,
  };
  const DESCRIPTORS = {
    __proto__: null,
    'gatt.characteristic_extended_properties': 0x2900,
    'gatt.characteristic_user_description': 0x2901,
    'gatt.client_characteristic_configuration': 0x2902,
    'gatt.server_characteristic_configuration': 0x2903,
    'gatt.characteristic_presentation_format': 0x2904,
    'gatt.characteristic_aggregate_format': 0x2905,
    valid_range: 0x2906, external_report_reference: 0x2907, report_reference: 0x2908,
    number_of_digitals: 0x2909, value_trigger_setting: 0x290a, es_configuration: 0x290b,
    es_measurement: 0x290c, es_trigger_setting: 0x290d, time_trigger_setting: 0x290e,
  };
  const HEX = '0123456789abcdef';
  const formatUuidAlias = (u32) => {
    let out = '';
    for (let s = 28; s >= 0; s -= 4) out += HEX[(u32 >>> s) & 0xf];
    return out + BASE_SUFFIX;
  };
  const isLowerHex = (c) => (c >= 48 && c <= 57) || (c >= 97 && c <= 102);
  const isUuidString = (s) => {
    if (s.length !== 36) return false;
    for (let i = 0; i < 36; i++) {
      const code = apply(strCharCodeAt, s, [i]);
      if (i === 8 || i === 13 || i === 18 || i === 23) {
        if (code !== 45) return false;
      } else if (!isLowerHex(code)) {
        return false;
      }
    }
    return true;
  };
  const toUint32 = (v) => {
    const n = NumberC(v);
    if (!isFiniteC(n) || n === 0) return 0;
    const t = mathTrunc(n);
    const m = t % 4294967296;
    return (m < 0 ? m + 4294967296 : m) >>> 0;
  };
  const resolveUuid = (arg, table, what) => {
    if (typeof arg === 'number') return formatUuidAlias(toUint32(arg));
    const s = StringC(arg);
    if (isUuidString(s)) return s;
    const alias = table[s];
    if (alias !== undefined) return formatUuidAlias(alias);
    throw new TypeErrorC(`Failed to execute '${what}' on 'BluetoothUUID': Invalid UUID or name '${s}'.`);
  };
  class BluetoothUUID {
    constructor() { throw illegal('BluetoothUUID'); }
    static getService(name) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'getService' on 'BluetoothUUID': 1 argument required.");
      return resolveUuid(name, SERVICES, 'getService');
    }
    static getCharacteristic(name) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'getCharacteristic' on 'BluetoothUUID': 1 argument required.");
      return resolveUuid(name, CHARACTERISTICS, 'getCharacteristic');
    }
    static getDescriptor(name) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'getDescriptor' on 'BluetoothUUID': 1 argument required.");
      return resolveUuid(name, DESCRIPTORS, 'getDescriptor');
    }
    static canonicalUUID(alias) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'canonicalUUID' on 'BluetoothUUID': 1 argument required.");
      const n = NumberC(alias);
      if (!isFiniteC(n)) throw new TypeErrorC("Failed to execute 'canonicalUUID' on 'BluetoothUUID': Value is not of type 'unsigned long'.");
      const t = mathTrunc(n);
      if (t < 0 || t > 0xffffffff) throw new TypeErrorC("Failed to execute 'canonicalUUID' on 'BluetoothUUID': Value is outside the 'unsigned long' value range.");
      return formatUuidAlias(t >>> 0);
    }
  }
  staticIdl(BluetoothUUID, ['getService', 'getCharacteristic', 'getDescriptor', 'canonicalUUID']);
  idl(BluetoothUUID, 'BluetoothUUID');

  // ---- Maplike helper -------------------------------------------------------------------------
  const defineMaplike = (cls, clsName, keyConvert) => {
    const mapOf = (self, what) => brandOf(self, clsName, what).map;
    const sizeGetter = function () { return apply(mapSize, mapOf(this, 'size'), []); };
    defineProperty(sizeGetter, 'name', { value: 'get size', configurable: true });
    defineProperty(cls.prototype, 'size', {
      configurable: true, enumerable: true,
      get: sizeGetter,
    });
    const methods = {
      entries() { return apply(mapEntries, mapOf(this, 'entries'), []); },
      keys() { return apply(mapKeys, mapOf(this, 'keys'), []); },
      values() { return apply(mapValues, mapOf(this, 'values'), []); },
      get(key) {
        if (arguments.length < 1) throw new TypeErrorC(`Failed to execute 'get' on '${clsName}': 1 argument required.`);
        return apply(mapGet, mapOf(this, 'get'), [keyConvert(key)]);
      },
      has(key) {
        if (arguments.length < 1) throw new TypeErrorC(`Failed to execute 'has' on '${clsName}': 1 argument required.`);
        return apply(mapHas, mapOf(this, 'has'), [keyConvert(key)]);
      },
      forEach(callbackfn, thisArg = undefined) {
        const m = mapOf(this, 'forEach');
        if (typeof callbackfn !== 'function') throw new TypeErrorC(`Failed to execute 'forEach' on '${clsName}': parameter 1 is not of type 'Function'.`);
        apply(mapForEach, m, [(v, k) => { apply(callbackfn, thisArg, [v, k, this]); }]);
      },
    };
    const names = objectKeys(methods);
    for (let i = 0; i < names.length; i++) {
      const k = names[i];
      defineProperty(cls.prototype, k, { configurable: true, enumerable: true, writable: true, value: methods[k] });
    }
    defineProperty(cls.prototype, symbolIterator, {
      configurable: true, writable: true,
      value: methods.entries,
    });
  };
  const keyU16 = (k) => toUint32(k) & 0xffff;
  const keyStr = (k) => StringC(k);

  // ---- Events and Filters ---------------------------------------------------------------------
  class ValueEvent extends EventC {
    constructor(type, initDict = {}) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to construct 'ValueEvent': 1 argument required.");
      const init = initDict === undefined || initDict === null ? {} : initDict;
      if (!isObj(init)) throw new TypeErrorC("Failed to construct 'ValueEvent': The provided value is not of type 'ValueEventInit'.");
      super(type, init);
      defineProperty(this, symbolToStringTag, { value: 'ValueEvent', configurable: true });
      weakMapSet(BRAND, this, { __cls: 'ValueEvent', value: init.value === undefined ? null : init.value });
    }
    get value() { return brandOf(this, 'ValueEvent', 'value').value; }
  }
  idl(ValueEvent, 'ValueEvent');

  class BluetoothManufacturerDataMap {
    constructor() { throw illegal('BluetoothManufacturerDataMap'); }
  }
  defineMaplike(BluetoothManufacturerDataMap, 'BluetoothManufacturerDataMap', keyU16);
  idl(BluetoothManufacturerDataMap, 'BluetoothManufacturerDataMap');

  class BluetoothServiceDataMap {
    constructor() { throw illegal('BluetoothServiceDataMap'); }
  }
  defineMaplike(BluetoothServiceDataMap, 'BluetoothServiceDataMap', keyStr);
  idl(BluetoothServiceDataMap, 'BluetoothServiceDataMap');

  const copyBufferSource = (v, what) => {
    if (isView(v)) {
      let buf, off, len;
      try {
        buf = apply(viewBuffer, v, []);
        off = apply(viewOffset, v, []);
        len = apply(viewLength, v, []);
      } catch (_) {
        buf = apply(dvBuffer, v, []);
        off = apply(dvOffset, v, []);
        len = apply(dvLength, v, []);
      }
      return apply(abSlice, buf, [off, off + len]);
    }
    if (isObj(v)) {
      try {
        const len = apply(abLength, v, []);
        return apply(abSlice, v, [0, len]);
      } catch (_) {}
    }
    throw new TypeErrorC(`${what}: The provided value is not of type '(ArrayBuffer or ArrayBufferView)'.`);
  };

  class BluetoothDataFilter {
    constructor(init = {}) {
      const d = init === undefined || init === null ? {} : init;
      if (!isObj(d)) throw new TypeErrorC("Failed to construct 'BluetoothDataFilter': The provided value is not of type 'BluetoothDataFilterInit'.");
      const dataPrefix = d.dataPrefix === undefined ? new ArrayBufferC(0) : copyBufferSource(d.dataPrefix, "Failed to construct 'BluetoothDataFilter'");
      const mask = d.mask === undefined ? new ArrayBufferC(0) : copyBufferSource(d.mask, "Failed to construct 'BluetoothDataFilter'");
      weakMapSet(BRAND, this, { __cls: 'BluetoothDataFilter', dataPrefix, mask });
    }
    get dataPrefix() { return brandOf(this, 'BluetoothDataFilter', 'dataPrefix').dataPrefix; }
    get mask() { return brandOf(this, 'BluetoothDataFilter', 'mask').mask; }
  }
  idl(BluetoothDataFilter, 'BluetoothDataFilter');

  class BluetoothManufacturerDataFilter {
    constructor(init = undefined) {
      const m = new MapC();
      if (init !== undefined && init !== null) {
        if (!isObj(init)) throw new TypeErrorC("Failed to construct 'BluetoothManufacturerDataFilter': parameter 1 is not of type 'object'.");
        const ks = objectKeys(init);
        for (let i = 0; i < ks.length; i++) {
          apply(mapSet, m, [keyU16(ks[i]), new BluetoothDataFilter(init[ks[i]])]);
        }
      }
      weakMapSet(BRAND, this, { __cls: 'BluetoothManufacturerDataFilter', map: m });
    }
  }
  defineMaplike(BluetoothManufacturerDataFilter, 'BluetoothManufacturerDataFilter', keyU16);
  idl(BluetoothManufacturerDataFilter, 'BluetoothManufacturerDataFilter');

  class BluetoothServiceDataFilter {
    constructor(init = undefined) {
      const m = new MapC();
      if (init !== undefined && init !== null) {
        if (!isObj(init)) throw new TypeErrorC("Failed to construct 'BluetoothServiceDataFilter': parameter 1 is not of type 'object'.");
        const ks = objectKeys(init);
        for (let i = 0; i < ks.length; i++) {
          apply(mapSet, m, [resolveUuid(ks[i], SERVICES, 'constructor'), new BluetoothDataFilter(init[ks[i]])]);
        }
      }
      weakMapSet(BRAND, this, { __cls: 'BluetoothServiceDataFilter', map: m });
    }
  }
  defineMaplike(BluetoothServiceDataFilter, 'BluetoothServiceDataFilter', keyStr);
  idl(BluetoothServiceDataFilter, 'BluetoothServiceDataFilter');

  class BluetoothLEScanFilter {
    constructor(init = {}) {
      const d = init === undefined || init === null ? {} : init;
      if (!isObj(d)) throw new TypeErrorC("Failed to construct 'BluetoothLEScanFilter': The provided value is not of type 'BluetoothLEScanFilterInit'.");
      const name = d.name === undefined ? null : StringC(d.name);
      const namePrefix = d.namePrefix === undefined ? null : StringC(d.namePrefix);
      const services = [];
      if (d.services !== undefined) {
        if (!isObj(d.services) || typeof d.services[symbolIterator] !== 'function') {
          throw new TypeErrorC("Failed to construct 'BluetoothLEScanFilter': 'services' is not iterable.");
        }
        const it = d.services[symbolIterator]();
        for (let step = it.next(); !step.done; step = it.next()) {
          append(services, resolveUuid(step.value, SERVICES, 'constructor'));
        }
      }
      freeze(services);
      weakMapSet(BRAND, this, {
        __cls: 'BluetoothLEScanFilter',
        name, namePrefix, services,
        manufacturerData: new BluetoothManufacturerDataFilter(d.manufacturerData),
        serviceData: new BluetoothServiceDataFilter(d.serviceData),
      });
    }
    get name() { return brandOf(this, 'BluetoothLEScanFilter', 'name').name; }
    get namePrefix() { return brandOf(this, 'BluetoothLEScanFilter', 'namePrefix').namePrefix; }
    get services() { return brandOf(this, 'BluetoothLEScanFilter', 'services').services; }
    get manufacturerData() { return brandOf(this, 'BluetoothLEScanFilter', 'manufacturerData').manufacturerData; }
    get serviceData() { return brandOf(this, 'BluetoothLEScanFilter', 'serviceData').serviceData; }
  }
  idl(BluetoothLEScanFilter, 'BluetoothLEScanFilter');

  class BluetoothLEScan {
    constructor() { throw illegal('BluetoothLEScan'); }
    get filters() { return brandOf(this, 'BluetoothLEScan', 'filters').filters; }
    get keepRepeatedDevices() { return brandOf(this, 'BluetoothLEScan', 'keepRepeatedDevices').keepRepeatedDevices; }
    get acceptAllAdvertisements() { return brandOf(this, 'BluetoothLEScan', 'acceptAllAdvertisements').acceptAllAdvertisements; }
    get active() { return brandOf(this, 'BluetoothLEScan', 'active').active; }
    stop() { brandOf(this, 'BluetoothLEScan', 'stop').active = false; }
  }
  idl(BluetoothLEScan, 'BluetoothLEScan');

  // ---- GATT and Device classes ----------------------------------------------------------------
  class BluetoothCharacteristicProperties {
    constructor() { throw illegal('BluetoothCharacteristicProperties'); }
    get broadcast() { return brandOf(this, 'BluetoothCharacteristicProperties', 'broadcast').broadcast; }
    get read() { return brandOf(this, 'BluetoothCharacteristicProperties', 'read').read; }
    get writeWithoutResponse() { return brandOf(this, 'BluetoothCharacteristicProperties', 'writeWithoutResponse').writeWithoutResponse; }
    get write() { return brandOf(this, 'BluetoothCharacteristicProperties', 'write').write; }
    get notify() { return brandOf(this, 'BluetoothCharacteristicProperties', 'notify').notify; }
    get indicate() { return brandOf(this, 'BluetoothCharacteristicProperties', 'indicate').indicate; }
    get authenticatedSignedWrites() { return brandOf(this, 'BluetoothCharacteristicProperties', 'authenticatedSignedWrites').authenticatedSignedWrites; }
    get reliableWrite() { return brandOf(this, 'BluetoothCharacteristicProperties', 'reliableWrite').reliableWrite; }
    get writableAuxiliaries() { return brandOf(this, 'BluetoothCharacteristicProperties', 'writableAuxiliaries').writableAuxiliaries; }
  }
  idl(BluetoothCharacteristicProperties, 'BluetoothCharacteristicProperties');

  // ---- Native async ops and device cache ------------------------------------------------------
  let nextOpId = 1;
  const pendingOps = new MapC();
  const deviceCache = new MapC(); // address -> WeakRef(BluetoothDevice)

  const makeError = (name, message) => {
    if (name === 'TypeError') return new TypeErrorC(message);
    return domException(name || 'NotSupportedError', message || 'Bluetooth operation failed.');
  };

  const toByteArray = (v, what) => {
    const ab = copyBufferSource(v, what);
    const u8 = new Uint8ArrayC(ab);
    const out = [];
    for (let i = 0; i < u8.length; i++) append(out, u8[i]);
    return out;
  };

  const toDataView = (arr) => {
    const len = arr ? arr.length : 0;
    const u8 = new Uint8ArrayC(len);
    for (let i = 0; i < len; i++) u8[i] = arr[i];
    return new DataViewC(u8.buffer);
  };

  const utf8ByteLength = (s) => {
    let bytes = 0;
    for (let i = 0; i < s.length; i++) {
      const c = apply(strCharCodeAt, s, [i]);
      if (c < 0x80) bytes += 1;
      else if (c < 0x800) bytes += 2;
      else if (c >= 0xd800 && c <= 0xdbff && i + 1 < s.length) {
        const next = apply(strCharCodeAt, s, [i + 1]);
        if (next >= 0xdc00 && next <= 0xdfff) {
          bytes += 4;
          i++;
        } else {
          bytes += 3;
        }
      } else {
        bytes += 3;
      }
    }
    return bytes;
  };

  const resolveGattUuid = (arg, table, what, cls, kind, kindPlural, ex) => {
    if (typeof arg === 'number') return formatUuidAlias(toUint32(arg));
    const s = StringC(arg);
    if (isUuidString(s)) return s;
    const alias = table[s];
    if (alias !== undefined) return formatUuidAlias(alias);
    throw new TypeErrorC(
      `Failed to execute '${what}' on '${cls}': Invalid ${kind} name: '${s}'. It must be a valid UUID alias (e.g. 0x1234), UUID (lowercase hex characters e.g. '00001234-0000-1000-8000-00805f9b34fb'), or recognized standard name from https://www.bluetooth.com/specifications/gatt/${kindPlural} e.g. '${ex}'.`
    );
  };

  const liveDevice = (address) => {
    const wr = apply(mapGet, deviceCache, [address]);
    return wr ? weakRefDeref(wr) : undefined;
  };

  const getOrCreateDevice = (info) => {
    const existing = liveDevice(info.address);
    if (existing) {
      const ds = weakMapGet(BRAND, existing);
      ds.name = info.name === undefined ? null : info.name;
      const gs = weakMapGet(BRAND, ds.gatt);
      gs.connected = !!info.connected;
      if (info.connGen !== undefined) gs.connGen = info.connGen;
      return existing;
    }
    const gatt = create(BluetoothRemoteGATTServer.prototype);
    const dev = new BluetoothDevice(token);
    weakMapSet(BRAND, gatt, {
      __cls: 'BluetoothRemoteGATTServer',
      device: dev,
      address: info.address,
      connected: !!info.connected,
      connGen: info.connGen || 0,
      servicesCache: new MapC(),
    });
    weakMapSet(BRAND, dev, {
      __cls: 'BluetoothDevice',
      id: info.id,
      address: info.address,
      name: info.name === undefined ? null : info.name,
      gatt,
      watching: false,
    });
    apply(mapSet, deviceCache, [info.address, newWeakRef(dev)]);
    return dev;
  };

  const invalidateGatt = (gattState, connGen) => {
    gattState.connected = false;
    if (connGen !== undefined) gattState.connGen = connGen;
    else gattState.connGen += 1;
    gattState.servicesCache = new MapC();
  };

  N.registerListener((payloadJson) => {
    const msg = jsonParse(payloadJson);
    if (msg.kind === 'op') {
      const pending = apply(mapGet, pendingOps, [msg.opId]);
      if (!pending) return;
      apply(mapDelete, pendingOps, [msg.opId]);
      if (msg.ok) pending.resolve(msg.value);
      else pending.reject(makeError(msg.name, msg.message));
      return;
    }
    if (msg.kind === 'disconnected') {
      const dev = liveDevice(msg.address);
      if (!dev) return;
      const ds = weakMapGet(BRAND, dev);
      const gs = weakMapGet(BRAND, ds.gatt);
      const wasConnected = gs.connected;
      invalidateGatt(gs, msg.connGen);
      if (wasConnected) {
        const ev = new EventC('gattserverdisconnected', { bubbles: true });
        apply(dispatchEvent, dev, [ev]);
      }
      return;
    }
    if (msg.kind === 'disabled') {
      const it = apply(mapEntries, deviceCache, []);
      for (let step = it.next(); !step.done; step = it.next()) {
        const dev = weakRefDeref(step.value[1]);
        if (dev) {
          const gs = weakMapGet(BRAND, weakMapGet(BRAND, dev).gatt);
          invalidateGatt(gs);
        }
      }
      const opIt = apply(mapEntries, pendingOps, []);
      for (let step = opIt.next(); !step.done; step = opIt.next()) {
        step.value[1].reject(domException('NetworkError', 'Bluetooth simulation disabled.'));
      }
      apply(mapClear, pendingOps, []);
    }
  });

  const makeProps = (p) => {
    const obj = create(BluetoothCharacteristicProperties.prototype);
    weakMapSet(BRAND, obj, {
      __cls: 'BluetoothCharacteristicProperties',
      broadcast: !!(p && p.broadcast),
      read: !!(p && p.read),
      writeWithoutResponse: !!(p && p.writeWithoutResponse),
      write: !!(p && p.write),
      notify: !!(p && p.notify),
      indicate: !!(p && p.indicate),
      authenticatedSignedWrites: !!(p && p.authenticatedSignedWrites),
      reliableWrite: !!(p && p.reliableWrite),
      writableAuxiliaries: !!(p && p.writableAuxiliaries),
    });
    return obj;
  };

  const makeService = (gattState, uuid) => {
    const cached = apply(mapGet, gattState.servicesCache, [uuid]);
    if (cached) return cached;
    const svc = new BluetoothRemoteGATTService(token);
    weakMapSet(BRAND, svc, {
      __cls: 'BluetoothRemoteGATTService',
      device: gattState.device,
      address: gattState.address,
      uuid,
      isPrimary: true,
      connGen: gattState.connGen,
      charsCache: new MapC(),
    });
    apply(mapSet, gattState.servicesCache, [uuid, svc]);
    return svc;
  };

  const makeCharacteristic = (svcState, info) => {
    const cached = apply(mapGet, svcState.charsCache, [info.uuid]);
    if (cached) return cached;
    const ch = new BluetoothRemoteGATTCharacteristic(token);
    weakMapSet(BRAND, ch, {
      __cls: 'BluetoothRemoteGATTCharacteristic',
      service: svcState.self,
      address: svcState.address,
      serviceUuid: svcState.uuid,
      uuid: info.uuid,
      properties: makeProps(info.properties),
      value: null,
      connGen: svcState.connGen,
      descsCache: new MapC(),
    });
    apply(mapSet, svcState.charsCache, [info.uuid, ch]);
    return ch;
  };

  const makeDescriptor = (chState, uuid) => {
    const cached = apply(mapGet, chState.descsCache, [uuid]);
    if (cached) return cached;
    const desc = create(BluetoothRemoteGATTDescriptor.prototype);
    weakMapSet(BRAND, desc, {
      __cls: 'BluetoothRemoteGATTDescriptor',
      characteristic: chState.self,
      address: chState.address,
      serviceUuid: chState.serviceUuid,
      charUuid: chState.uuid,
      uuid,
      value: null,
      connGen: chState.connGen,
    });
    apply(mapSet, chState.descsCache, [uuid, desc]);
    return desc;
  };

  class BluetoothRemoteGATTDescriptor {
    constructor() { throw illegal('BluetoothRemoteGATTDescriptor'); }
    get characteristic() { return brandOf(this, 'BluetoothRemoteGATTDescriptor', 'characteristic').characteristic; }
    get uuid() { return brandOf(this, 'BluetoothRemoteGATTDescriptor', 'uuid').uuid; }
    get value() { return brandOf(this, 'BluetoothRemoteGATTDescriptor', 'value').value; }
    readValue() {
      return new PromiseC((resolve, reject) => {
        try {
          const st = brandOf(this, 'BluetoothRemoteGATTDescriptor', 'readValue');
          const opId = nextOpId++;
          N.defer(() => {
            try {
              const res = jsonParse(N.startDescOp(st.address, st.connGen, st.serviceUuid, st.charUuid, st.uuid, 'read', null, opId));
              if (!res.ok) return reject(makeError(res.name, res.message));
              apply(mapSet, pendingOps, [opId, {
                resolve: (v) => {
                  const dv = toDataView(v && v.data);
                  st.value = dv;
                  resolve(dv);
                },
                reject,
              }]);
            } catch (e) {
              reject(e);
            }
          });
        } catch (e) {
          reject(e);
        }
      });
    }
    writeValue(value) {
      return new PromiseC((resolve, reject) => {
        try {
          const st = brandOf(this, 'BluetoothRemoteGATTDescriptor', 'writeValue');
          if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'writeValue' on 'BluetoothRemoteGATTDescriptor': 1 argument required.");
          const bytes = toByteArray(value, "Failed to execute 'writeValue' on 'BluetoothRemoteGATTDescriptor'");
          const opId = nextOpId++;
          N.defer(() => {
            try {
              const res = jsonParse(N.startDescOp(st.address, st.connGen, st.serviceUuid, st.charUuid, st.uuid, 'write', jsonStringify(bytes), opId));
              if (!res.ok) return reject(makeError(res.name, res.message));
              apply(mapSet, pendingOps, [opId, { resolve: () => resolve(undefined), reject }]);
            } catch (e) {
              reject(e);
            }
          });
        } catch (e) {
          reject(e);
        }
      });
    }
  }
  idl(BluetoothRemoteGATTDescriptor, 'BluetoothRemoteGATTDescriptor');

  class BluetoothRemoteGATTCharacteristic extends EventTargetC {
    constructor(...args) {
      if (args[0] !== token) throw illegal('BluetoothRemoteGATTCharacteristic');
      super();
    }
    get service() { return brandOf(this, 'BluetoothRemoteGATTCharacteristic', 'service').service; }
    get uuid() { return brandOf(this, 'BluetoothRemoteGATTCharacteristic', 'uuid').uuid; }
    get properties() { return brandOf(this, 'BluetoothRemoteGATTCharacteristic', 'properties').properties; }
    get value() { return brandOf(this, 'BluetoothRemoteGATTCharacteristic', 'value').value; }
    getDescriptor(descriptor) {
      return new PromiseC((resolve, reject) => {
        try {
          const st = brandOf(this, 'BluetoothRemoteGATTCharacteristic', 'getDescriptor');
          if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'getDescriptor' on 'BluetoothRemoteGATTCharacteristic': 1 argument required.");
          const uuid = resolveGattUuid(descriptor, DESCRIPTORS, 'getDescriptor', 'BluetoothRemoteGATTCharacteristic', 'Descriptor', 'descriptors', 'gatt.characteristic_user_description');
          N.defer(() => {
            const res = jsonParse(N.getDescriptors(st.address, st.connGen, st.serviceUuid, st.uuid, uuid));
            if (!res.ok) return reject(makeError(res.name, res.message));
            st.self = this;
            resolve(makeDescriptor(st, res.uuids[0]));
          });
        } catch (e) {
          reject(e);
        }
      });
    }
    getDescriptors(descriptor = undefined) {
      return new PromiseC((resolve, reject) => {
        try {
          const st = brandOf(this, 'BluetoothRemoteGATTCharacteristic', 'getDescriptors');
          const uuid = descriptor !== undefined
            ? resolveGattUuid(descriptor, DESCRIPTORS, 'getDescriptors', 'BluetoothRemoteGATTCharacteristic', 'Descriptor', 'descriptors', 'gatt.characteristic_user_description')
            : null;
          N.defer(() => {
            const res = jsonParse(N.getDescriptors(st.address, st.connGen, st.serviceUuid, st.uuid, uuid));
            if (!res.ok) return reject(makeError(res.name, res.message));
            st.self = this;
            const out = [];
            for (let i = 0; i < res.uuids.length; i++) append(out, makeDescriptor(st, res.uuids[i]));
            resolve(out);
          });
        } catch (e) {
          reject(e);
        }
      });
    }
    readValue() {
      return new PromiseC((resolve, reject) => {
        try {
          const st = brandOf(this, 'BluetoothRemoteGATTCharacteristic', 'readValue');
          const opId = nextOpId++;
          N.defer(() => {
            const res = jsonParse(N.startCharOp(st.address, st.connGen, st.serviceUuid, st.uuid, 'read', null, opId));
            if (!res.ok) return reject(makeError(res.name, res.message));
            apply(mapSet, pendingOps, [opId, {
              resolve: (v) => {
                const dv = toDataView(v && v.data);
                st.value = dv;
                const ev = new EventC('characteristicvaluechanged', { bubbles: true });
                apply(dispatchEvent, this, [ev]);
                resolve(dv);
              },
              reject,
            }]);
          });
        } catch (e) {
          reject(e);
        }
      });
    }
    writeValue(value) {
      return writeImpl(this, 'write', 'writeValue', arguments.length, value);
    }
    writeValueWithResponse(value) {
      return writeImpl(this, 'write-with-response', 'writeValueWithResponse', arguments.length, value);
    }
    writeValueWithoutResponse(value) {
      return writeImpl(this, 'write-without-response', 'writeValueWithoutResponse', arguments.length, value);
    }
    startNotifications() {
      return new PromiseC((resolve, reject) => {
        try {
          const st = brandOf(this, 'BluetoothRemoteGATTCharacteristic', 'startNotifications');
          const opId = nextOpId++;
          N.defer(() => {
            const res = jsonParse(N.startCharOp(st.address, st.connGen, st.serviceUuid, st.uuid, 'subscribe-to-notifications', null, opId));
            if (!res.ok) return reject(makeError(res.name, res.message));
            apply(mapSet, pendingOps, [opId, { resolve: () => resolve(this), reject }]);
          });
        } catch (e) {
          reject(e);
        }
      });
    }
    stopNotifications() {
      return new PromiseC((resolve, reject) => {
        try {
          const st = brandOf(this, 'BluetoothRemoteGATTCharacteristic', 'stopNotifications');
          const opId = nextOpId++;
          N.defer(() => {
            const res = jsonParse(N.startCharOp(st.address, st.connGen, st.serviceUuid, st.uuid, 'unsubscribe-from-notifications', null, opId));
            if (!res.ok) return reject(makeError(res.name, res.message));
            apply(mapSet, pendingOps, [opId, { resolve: () => resolve(this), reject }]);
          });
        } catch (e) {
          reject(e);
        }
      });
    }
  }
  const writeImpl = (self, opType, methodName, argc, value) => new PromiseC((resolve, reject) => {
    try {
      const st = brandOf(self, 'BluetoothRemoteGATTCharacteristic', methodName);
      if (argc < 1) throw new TypeErrorC(`Failed to execute '${methodName}' on 'BluetoothRemoteGATTCharacteristic': 1 argument required.`);
      const bytes = toByteArray(value, `Failed to execute '${methodName}' on 'BluetoothRemoteGATTCharacteristic'`);
      const opId = nextOpId++;
      N.defer(() => {
        const res = jsonParse(N.startCharOp(st.address, st.connGen, st.serviceUuid, st.uuid, opType, jsonStringify(bytes), opId));
        if (!res.ok) return reject(makeError(res.name, res.message));
        if (!res.pending) return resolve(undefined);
        apply(mapSet, pendingOps, [opId, { resolve: () => resolve(undefined), reject }]);
      });
    } catch (e) {
      reject(e);
    }
  });
  handler(BluetoothRemoteGATTCharacteristic, 'characteristicvaluechanged', (o) => brandOf(o, 'BluetoothRemoteGATTCharacteristic', 'oncharacteristicvaluechanged'));
  idl(BluetoothRemoteGATTCharacteristic, 'BluetoothRemoteGATTCharacteristic');

  class BluetoothRemoteGATTService extends EventTargetC {
    constructor(...args) {
      if (args[0] !== token) throw illegal('BluetoothRemoteGATTService');
      super();
    }
    get device() { return brandOf(this, 'BluetoothRemoteGATTService', 'device').device; }
    get uuid() { return brandOf(this, 'BluetoothRemoteGATTService', 'uuid').uuid; }
    get isPrimary() { return brandOf(this, 'BluetoothRemoteGATTService', 'isPrimary').isPrimary; }
    getCharacteristic(characteristic) {
      return new PromiseC((resolve, reject) => {
        try {
          const st = brandOf(this, 'BluetoothRemoteGATTService', 'getCharacteristic');
          if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'getCharacteristic' on 'BluetoothRemoteGATTService': 1 argument required.");
          const uuid = resolveGattUuid(characteristic, CHARACTERISTICS, 'getCharacteristic', 'BluetoothRemoteGATTService', 'Characteristic', 'characteristics', 'aerobic_heart_rate_lower_limit');
          N.defer(() => {
            const res = jsonParse(N.getCharacteristics(st.address, st.connGen, st.uuid, uuid));
            if (!res.ok) return reject(makeError(res.name, res.message));
            st.self = this;
            resolve(makeCharacteristic(st, res.characteristics[0]));
          });
        } catch (e) {
          reject(e);
        }
      });
    }
    getCharacteristics(characteristic = undefined) {
      return new PromiseC((resolve, reject) => {
        try {
          const st = brandOf(this, 'BluetoothRemoteGATTService', 'getCharacteristics');
          const uuid = characteristic !== undefined
            ? resolveGattUuid(characteristic, CHARACTERISTICS, 'getCharacteristics', 'BluetoothRemoteGATTService', 'Characteristic', 'characteristics', 'aerobic_heart_rate_lower_limit')
            : null;
          N.defer(() => {
            const res = jsonParse(N.getCharacteristics(st.address, st.connGen, st.uuid, uuid));
            if (!res.ok) return reject(makeError(res.name, res.message));
            st.self = this;
            const out = [];
            for (let i = 0; i < res.characteristics.length; i++) append(out, makeCharacteristic(st, res.characteristics[i]));
            resolve(out);
          });
        } catch (e) {
          reject(e);
        }
      });
    }
    getIncludedService(service) {
      return run(() => {
        brandOf(this, 'BluetoothRemoteGATTService', 'getIncludedService');
        if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'getIncludedService' on 'BluetoothRemoteGATTService': 1 argument required.");
        resolveGattUuid(service, SERVICES, 'getIncludedService', 'BluetoothRemoteGATTService', 'Service', 'services', 'alert_notification');
        throw notFound('No Included Services found in service.');
      });
    }
    getIncludedServices(service = undefined) {
      return run(() => {
        brandOf(this, 'BluetoothRemoteGATTService', 'getIncludedServices');
        if (service !== undefined) resolveGattUuid(service, SERVICES, 'getIncludedServices', 'BluetoothRemoteGATTService', 'Service', 'services', 'alert_notification');
        throw notFound('No Included Services found in service.');
      });
    }
  }
  handler(BluetoothRemoteGATTService, 'characteristicvaluechanged', (o) => brandOf(o, 'BluetoothRemoteGATTService', 'oncharacteristicvaluechanged'));
  handler(BluetoothRemoteGATTService, 'serviceadded', (o) => brandOf(o, 'BluetoothRemoteGATTService', 'onserviceadded'));
  handler(BluetoothRemoteGATTService, 'servicechanged', (o) => brandOf(o, 'BluetoothRemoteGATTService', 'onservicechanged'));
  handler(BluetoothRemoteGATTService, 'serviceremoved', (o) => brandOf(o, 'BluetoothRemoteGATTService', 'onserviceremoved'));
  idl(BluetoothRemoteGATTService, 'BluetoothRemoteGATTService');

  class BluetoothRemoteGATTServer {
    constructor() { throw illegal('BluetoothRemoteGATTServer'); }
    get device() { return brandOf(this, 'BluetoothRemoteGATTServer', 'device').device; }
    get connected() {
      const st = brandOf(this, 'BluetoothRemoteGATTServer', 'connected');
      return st.connected && jsonParse(N.connStatus(st.address)).connected;
    }
    connect() {
      return new PromiseC((resolve, reject) => {
        try {
          const st = brandOf(this, 'BluetoothRemoteGATTServer', 'connect');
          const opId = nextOpId++;
          N.defer(() => {
            const res = jsonParse(N.gattConnect(st.address, opId));
            if (!res.ok) return reject(makeError(res.name, res.message));
            if (res.done) {
              st.connected = true;
              st.connGen = res.connGen;
              return resolve(this);
            }
            apply(mapSet, pendingOps, [opId, {
              resolve: (v) => {
                st.connected = true;
                st.connGen = v.connGen;
                resolve(this);
              },
              reject,
            }]);
          });
        } catch (e) {
          reject(e);
        }
      });
    }
    disconnect() {
      const st = brandOf(this, 'BluetoothRemoteGATTServer', 'disconnect');
      const wasConnected = st.connected;
      invalidateGatt(st);
      N.gattDisconnect(st.address);
      if (wasConnected) {
        const ev = new EventC('gattserverdisconnected', { bubbles: true });
        apply(dispatchEvent, st.device, [ev]);
      }
    }
    getPrimaryService(service) {
      return new PromiseC((resolve, reject) => {
        try {
          const st = brandOf(this, 'BluetoothRemoteGATTServer', 'getPrimaryService');
          if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'getPrimaryService' on 'BluetoothRemoteGATTServer': 1 argument required.");
          const uuid = resolveGattUuid(service, SERVICES, 'getPrimaryService', 'BluetoothRemoteGATTServer', 'Service', 'services', 'alert_notification');
          N.defer(() => {
            if (!st.connected) {
              return reject(domException('NetworkError', 'GATT Server is disconnected. Cannot retrieve services. (Re)connect first with `device.gatt.connect`.'));
            }
            const res = jsonParse(N.getPrimaryServices(st.address, st.connGen, uuid));
            if (!res.ok) return reject(makeError(res.name, res.message));
            resolve(makeService(st, res.uuids[0]));
          });
        } catch (e) {
          reject(e);
        }
      });
    }
    getPrimaryServices(service = undefined) {
      return new PromiseC((resolve, reject) => {
        try {
          const st = brandOf(this, 'BluetoothRemoteGATTServer', 'getPrimaryServices');
          const uuid = service !== undefined
            ? resolveGattUuid(service, SERVICES, 'getPrimaryServices', 'BluetoothRemoteGATTServer', 'Service', 'services', 'alert_notification')
            : null;
          N.defer(() => {
            if (!st.connected) {
              return reject(domException('NetworkError', 'GATT Server is disconnected. Cannot retrieve services. (Re)connect first with `device.gatt.connect`.'));
            }
            const res = jsonParse(N.getPrimaryServices(st.address, st.connGen, uuid));
            if (!res.ok) return reject(makeError(res.name, res.message));
            const out = [];
            for (let i = 0; i < res.uuids.length; i++) append(out, makeService(st, res.uuids[i]));
            resolve(out);
          });
        } catch (e) {
          reject(e);
        }
      });
    }
  }
  idl(BluetoothRemoteGATTServer, 'BluetoothRemoteGATTServer');

  class BluetoothDevice extends EventTargetC {
    constructor(...args) {
      if (args[0] !== token) throw illegal('BluetoothDevice');
      super();
      defineProperty(this, symbolToStringTag, { value: 'BluetoothDevice', configurable: true });
    }
    get id() { return brandOf(this, 'BluetoothDevice', 'id').id; }
    get name() { return brandOf(this, 'BluetoothDevice', 'name').name; }
    get gatt() { return brandOf(this, 'BluetoothDevice', 'gatt').gatt; }
    get watchingAdvertisements() { return brandOf(this, 'BluetoothDevice', 'watchingAdvertisements').watching; }
    forget() {
      return run(() => {
        const st = brandOf(this, 'BluetoothDevice', 'forget');
        N.forgetDevice(st.address);
        const gs = weakMapGet(BRAND, st.gatt);
        invalidateGatt(gs);
        return undefined;
      });
    }
    watchAdvertisements(options = {}) {
      return run(() => {
        brandOf(this, 'BluetoothDevice', 'watchAdvertisements');
        const opts = options === undefined || options === null ? {} : options;
        if (!isObj(opts)) throw new TypeErrorC("Failed to execute 'watchAdvertisements' on 'BluetoothDevice': The provided value is not of type 'WatchAdvertisementsOptions'.");
        throw notSupported('Bluetooth advertisement watching is not supported.');
      });
    }
  }
  handler(BluetoothDevice, 'advertisementreceived', (o) => brandOf(o, 'BluetoothDevice', 'onadvertisementreceived'));
  handler(BluetoothDevice, 'gattserverdisconnected', (o) => brandOf(o, 'BluetoothDevice', 'ongattserverdisconnected'));
  handler(BluetoothDevice, 'characteristicvaluechanged', (o) => brandOf(o, 'BluetoothDevice', 'oncharacteristicvaluechanged'));
  handler(BluetoothDevice, 'serviceadded', (o) => brandOf(o, 'BluetoothDevice', 'onserviceadded'));
  handler(BluetoothDevice, 'servicechanged', (o) => brandOf(o, 'BluetoothDevice', 'onservicechanged'));
  handler(BluetoothDevice, 'serviceremoved', (o) => brandOf(o, 'BluetoothDevice', 'onserviceremoved'));
  idl(BluetoothDevice, 'BluetoothDevice');

  class BluetoothAdvertisingEvent extends EventC {
    constructor(type, init) {
      if (arguments.length < 2) throw new TypeErrorC("Failed to construct 'BluetoothAdvertisingEvent': 2 arguments required.");
      if (!isObj(init)) throw new TypeErrorC("Failed to construct 'BluetoothAdvertisingEvent': The provided value is not of type 'BluetoothAdvertisingEventInit'.");
      super(type, init);
      const dev = weakMapGet(BRAND, init.device);
      if (!dev || dev.__cls !== 'BluetoothDevice') {
        throw new TypeErrorC("Failed to construct 'BluetoothAdvertisingEvent': Failed to read the 'device' property from 'BluetoothAdvertisingEventInit': Required member is not of type 'BluetoothDevice'.");
      }
      const uuids = [];
      if (init.uuids !== undefined) {
        if (!isObj(init.uuids) || typeof init.uuids[symbolIterator] !== 'function') {
          throw new TypeErrorC("Failed to construct 'BluetoothAdvertisingEvent': 'uuids' is not iterable.");
        }
        const it = init.uuids[symbolIterator]();
        for (let step = it.next(); !step.done; step = it.next()) {
          append(uuids, typeof step.value === 'number' ? formatUuidAlias(toUint32(step.value)) : StringC(step.value));
        }
      }
      freeze(uuids);
      let manufacturerData = init.manufacturerData;
      if (manufacturerData !== undefined) {
        const mb = weakMapGet(BRAND, manufacturerData);
        if (!mb || mb.__cls !== 'BluetoothManufacturerDataMap') {
          throw new TypeErrorC("Failed to construct 'BluetoothAdvertisingEvent': 'manufacturerData' is not of type 'BluetoothManufacturerDataMap'.");
        }
      } else {
        manufacturerData = create(BluetoothManufacturerDataMap.prototype);
        weakMapSet(BRAND, manufacturerData, { __cls: 'BluetoothManufacturerDataMap', map: new MapC() });
      }
      let serviceData = init.serviceData;
      if (serviceData !== undefined) {
        const sb = weakMapGet(BRAND, serviceData);
        if (!sb || sb.__cls !== 'BluetoothServiceDataMap') {
          throw new TypeErrorC("Failed to construct 'BluetoothAdvertisingEvent': 'serviceData' is not of type 'BluetoothServiceDataMap'.");
        }
      } else {
        serviceData = create(BluetoothServiceDataMap.prototype);
        weakMapSet(BRAND, serviceData, { __cls: 'BluetoothServiceDataMap', map: new MapC() });
      }
      weakMapSet(BRAND, this, {
        __cls: 'BluetoothAdvertisingEvent',
        device: init.device,
        uuids,
        name: init.name === undefined ? null : StringC(init.name),
        appearance: init.appearance === undefined ? null : toUint32(init.appearance) & 0xffff,
        txPower: init.txPower === undefined ? null : ((toUint32(init.txPower) & 0xff) << 24) >> 24,
        rssi: init.rssi === undefined ? null : ((toUint32(init.rssi) & 0xff) << 24) >> 24,
        manufacturerData,
        serviceData,
      });
    }
    get device() { return brandOf(this, 'BluetoothAdvertisingEvent', 'device').device; }
    get uuids() { return brandOf(this, 'BluetoothAdvertisingEvent', 'uuids').uuids; }
    get name() { return brandOf(this, 'BluetoothAdvertisingEvent', 'name').name; }
    get appearance() { return brandOf(this, 'BluetoothAdvertisingEvent', 'appearance').appearance; }
    get txPower() { return brandOf(this, 'BluetoothAdvertisingEvent', 'txPower').txPower; }
    get rssi() { return brandOf(this, 'BluetoothAdvertisingEvent', 'rssi').rssi; }
    get manufacturerData() { return brandOf(this, 'BluetoothAdvertisingEvent', 'manufacturerData').manufacturerData; }
    get serviceData() { return brandOf(this, 'BluetoothAdvertisingEvent', 'serviceData').serviceData; }
  }
  idl(BluetoothAdvertisingEvent, 'BluetoothAdvertisingEvent');

  // PermissionResult classes inherit from PermissionStatus.
  const PermissionStatusC = N.permissionStatus();
  class BluetoothPermissionResult extends PermissionStatusC {
    constructor() { throw illegal('BluetoothPermissionResult'); }
    get devices() { return brandOf(this, 'BluetoothPermissionResult', 'devices').devices; }
    set devices(v) { brandOf(this, 'BluetoothPermissionResult', 'devices').devices = freeze(isArray(v) ? v : []); }
  }
  idl(BluetoothPermissionResult, 'BluetoothPermissionResult');

  class BluetoothLEScanPermissionResult extends PermissionStatusC {
    constructor() { throw illegal('BluetoothLEScanPermissionResult'); }
    get scans() { return brandOf(this, 'BluetoothLEScanPermissionResult', 'scans').scans; }
    set scans(v) { brandOf(this, 'BluetoothLEScanPermissionResult', 'scans').scans = freeze(isArray(v) ? v : []); }
  }
  idl(BluetoothLEScanPermissionResult, 'BluetoothLEScanPermissionResult');

  // ---- Bluetooth ------------------------------------------------------------------------------
  const checkAccess = (what) => {
    if (!N.active()) throw security(`Failed to execute '${what}' on 'Bluetooth': The document is not fully active.`);
    if (N.opaqueTop()) throw security(`Failed to execute '${what}' on 'Bluetooth': Access to Web Bluetooth API is denied from an opaque origin.`);
    if (!N.allowed(true)) throw security(`Failed to execute '${what}' on 'Bluetooth': Access to the feature "bluetooth" is disallowed by permissions policy.`);
  };

  const iterateArray = (val, fn, what) => {
    if (!isObj(val) || typeof val[symbolIterator] !== 'function') {
      throw new TypeErrorC(`Failed to execute 'requestDevice' on 'Bluetooth': ${what} is not iterable.`);
    }
    const out = [];
    const it = val[symbolIterator]();
    for (let step = it.next(); !step.done; step = it.next()) append(out, fn(step.value));
    return out;
  };

  const canonicalizeDataFilter = (entry, what) => {
    if (!isObj(entry)) throw new TypeErrorC(`Failed to execute 'requestDevice' on 'Bluetooth': Invalid ${what} filter.`);
    const hasPrefix = entry.dataPrefix !== undefined;
    const hasMask = entry.mask !== undefined;
    let dataPrefix = [];
    if (hasPrefix) {
      dataPrefix = toByteArray(entry.dataPrefix, "Failed to execute 'requestDevice' on 'Bluetooth'");
      if (dataPrefix.length === 0) {
        throw new TypeErrorC("Failed to execute 'requestDevice' on 'Bluetooth': 'dataPrefix' cannot be empty.");
      }
    }
    let mask = [];
    if (hasMask) {
      if (!hasPrefix) {
        throw new TypeErrorC("Failed to execute 'requestDevice' on 'Bluetooth': 'mask' requires 'dataPrefix'.");
      }
      mask = toByteArray(entry.mask, "Failed to execute 'requestDevice' on 'Bluetooth'");
      if (mask.length !== dataPrefix.length) {
        throw new TypeErrorC("Failed to execute 'requestDevice' on 'Bluetooth': 'mask' size must equal 'dataPrefix' size.");
      }
    } else if (hasPrefix) {
      for (let i = 0; i < dataPrefix.length; i++) append(mask, 0xff);
    }
    return { dataPrefix, mask };
  };

  const canonicalizeFilter = (f) => {
    if (!isObj(f)) throw new TypeErrorC("Failed to execute 'requestDevice' on 'Bluetooth': Filter must be an object.");
    const out = { services: null, name: null, namePrefix: null, manufacturerData: [], serviceData: [] };
    let hasMember = false;
    if (f.services !== undefined) {
      hasMember = true;
      out.services = iterateArray(
        f.services,
        (u) => resolveGattUuid(u, SERVICES, 'requestDevice', 'Bluetooth', 'Service', 'services', 'alert_notification'),
        "'services'"
      );
      if (out.services.length === 0) {
        throw new TypeErrorC("Failed to execute 'requestDevice' on 'Bluetooth': 'services' member must be non-empty.");
      }
    }
    if (f.name !== undefined) {
      hasMember = true;
      const s = StringC(f.name);
      if (utf8ByteLength(s) > 248) {
        throw new TypeErrorC("Failed to execute 'requestDevice' on 'Bluetooth': A device name can't be longer than 248 bytes.");
      }
      out.name = s;
    }
    if (f.namePrefix !== undefined) {
      hasMember = true;
      const s = StringC(f.namePrefix);
      if (s.length === 0) {
        throw new TypeErrorC("Failed to execute 'requestDevice' on 'Bluetooth': 'namePrefix' cannot be empty.");
      }
      if (utf8ByteLength(s) > 248) {
        throw new TypeErrorC("Failed to execute 'requestDevice' on 'Bluetooth': A device name can't be longer than 248 bytes.");
      }
      out.namePrefix = s;
    }
    if (f.manufacturerData !== undefined) {
      hasMember = true;
      const seenCompanies = new MapC();
      out.manufacturerData = iterateArray(f.manufacturerData, (m) => {
        if (!isObj(m) || m.companyIdentifier === undefined) {
          throw new TypeErrorC("Failed to execute 'requestDevice' on 'Bluetooth': 'companyIdentifier' is required.");
        }
        const n = NumberC(m.companyIdentifier);
        if (!isFiniteC(n) || n < 0 || n > 65535) {
          throw new TypeErrorC("Failed to execute 'requestDevice' on 'Bluetooth': Value is outside the 'unsigned short' value range.");
        }
        const companyIdentifier = mathTrunc(n);
        if (apply(mapHas, seenCompanies, [companyIdentifier])) {
          throw new TypeErrorC("Failed to execute 'requestDevice' on 'Bluetooth': Manufacturer data company identifier must be unique.");
        }
        apply(mapSet, seenCompanies, [companyIdentifier, true]);
        const df = canonicalizeDataFilter(m, 'manufacturerData');
        return { companyIdentifier, dataPrefix: df.dataPrefix, mask: df.mask };
      }, "'manufacturerData'");
      if (out.manufacturerData.length === 0) {
        throw new TypeErrorC("Failed to execute 'requestDevice' on 'Bluetooth': 'manufacturerData' member must be non-empty.");
      }
    }
    if (f.serviceData !== undefined) {
      hasMember = true;
      const seenServices = new MapC();
      out.serviceData = iterateArray(f.serviceData, (sd) => {
        if (!isObj(sd) || sd.service === undefined) {
          throw new TypeErrorC("Failed to execute 'requestDevice' on 'Bluetooth': 'service' is required.");
        }
        const service = resolveGattUuid(sd.service, SERVICES, 'requestDevice', 'Bluetooth', 'Service', 'services', 'alert_notification');
        if (apply(mapHas, seenServices, [service])) {
          throw new TypeErrorC("Failed to execute 'requestDevice' on 'Bluetooth': Service data UUID must be unique.");
        }
        apply(mapSet, seenServices, [service, true]);
        const df = canonicalizeDataFilter(sd, 'serviceData');
        return { service, dataPrefix: df.dataPrefix, mask: df.mask };
      }, "'serviceData'");
      if (out.serviceData.length === 0) {
        throw new TypeErrorC("Failed to execute 'requestDevice' on 'Bluetooth': 'serviceData' member must be non-empty.");
      }
    }
    if (!hasMember) {
      throw new TypeErrorC("Failed to execute 'requestDevice' on 'Bluetooth': A filter must restrict the devices in some way.");
    }
    return out;
  };

  const canonicalizeOptions = (opts) => {
    const acceptAll = !!opts.acceptAllDevices;
    const hasFilters = opts.filters !== undefined;
    if (opts.exclusionFilters !== undefined && !hasFilters) {
      throw new TypeErrorC("Failed to execute 'requestDevice' on 'Bluetooth': 'filters' member must be present if 'exclusionFilters' is present.");
    }
    if (acceptAll === hasFilters) {
      throw new TypeErrorC("Failed to execute 'requestDevice' on 'Bluetooth': Either 'filters' should be present or 'acceptAllDevices' should be true, but not both.");
    }
    let filters = [];
    if (hasFilters) {
      filters = iterateArray(opts.filters, canonicalizeFilter, "'filters'");
      if (filters.length === 0) {
        throw new TypeErrorC("Failed to execute 'requestDevice' on 'Bluetooth': 'filters' member must be non-empty to find any devices.");
      }
    }
    let exclusionFilters = [];
    if (opts.exclusionFilters !== undefined) {
      exclusionFilters = iterateArray(opts.exclusionFilters, canonicalizeFilter, "'exclusionFilters'");
      if (exclusionFilters.length === 0) {
        throw new TypeErrorC("Failed to execute 'requestDevice' on 'Bluetooth': 'exclusionFilters' member must be non-empty to exclude any device.");
      }
    }
    let optionalServices = [];
    if (opts.optionalServices !== undefined) {
      optionalServices = iterateArray(
        opts.optionalServices,
        (u) => resolveGattUuid(u, SERVICES, 'requestDevice', 'Bluetooth', 'Service', 'services', 'alert_notification'),
        "'optionalServices'"
      );
    }
    if (opts.optionalManufacturerData !== undefined) {
      iterateArray(opts.optionalManufacturerData, (cid) => {
        const n = NumberC(cid);
        if (!isFiniteC(n) || n < 0 || n > 65535) {
          throw new TypeErrorC("Failed to execute 'requestDevice' on 'Bluetooth': Value is outside the 'unsigned short' value range.");
        }
        return mathTrunc(n);
      }, "'optionalManufacturerData'");
    }
    return { filters, exclusionFilters, acceptAllDevices: acceptAll, optionalServices };
  };

  class Bluetooth extends EventTargetC {
    constructor(...args) {
      if (args[0] !== token) throw illegal('Bluetooth');
      super();
      defineProperty(this, symbolToStringTag, { value: 'Bluetooth', configurable: true });
      weakMapSet(BRAND, this, { __cls: 'Bluetooth', referringDevice: null });
    }
    get referringDevice() { return brandOf(this, 'Bluetooth', 'referringDevice').referringDevice; }
    getAvailability() {
      return run(() => {
        brandOf(this, 'Bluetooth', 'getAvailability');
        return N.whenActivated(() => {
          if (!N.active() || N.opaqueTop() || !N.allowed(false)) return false;
          return N.getAvailability();
        });
      });
    }
    getDevices() {
      return run(() => {
        brandOf(this, 'Bluetooth', 'getDevices');
        return N.whenActivated(() => {
          checkAccess('getDevices');
          const list = jsonParse(N.getDevices());
          const out = [];
          for (let i = 0; i < list.length; i++) append(out, getOrCreateDevice(list[i]));
          return out;
        });
      });
    }
    requestDevice(options = {}) {
      return new PromiseC((resolve, reject) => {
        try {
          brandOf(this, 'Bluetooth', 'requestDevice');
          checkAccess('requestDevice');
          if (!N.hasActivation()) {
            throw security("Failed to execute 'requestDevice' on 'Bluetooth': Must be handling a user gesture to show a permission request.");
          }
          const opts = options === undefined || options === null ? {} : options;
          if (!isObj(opts)) throw new TypeErrorC("Failed to execute 'requestDevice' on 'Bluetooth': The provided value is not of type 'RequestDeviceOptions'.");
          const canon = canonicalizeOptions(opts);
          const opId = nextOpId++;
          apply(mapSet, pendingOps, [opId, {
            resolve: (info) => resolve(getOrCreateDevice(info)),
            reject,
          }]);
          const res = jsonParse(N.requestDevice(jsonStringify(canon), opId));
          if (!res.ok) {
            apply(mapDelete, pendingOps, [opId]);
            reject(makeError(res.name, res.message));
          }
        } catch (e) {
          reject(e);
        }
      });
    }
    requestLEScan(options = {}) {
      return run(() => {
        brandOf(this, 'Bluetooth', 'requestLEScan');
        return N.whenActivated(() => {
          checkAccess('requestLEScan');
          const opts = options === undefined || options === null ? {} : options;
          if (!isObj(opts)) throw new TypeErrorC("Failed to execute 'requestLEScan' on 'Bluetooth': The provided value is not of type 'BluetoothLEScanOptions'.");
          throw notSupported('Bluetooth LE scanning is not supported.');
        });
      });
    }
  }
  handler(Bluetooth, 'availabilitychanged', (o) => brandOf(o, 'Bluetooth', 'onavailabilitychanged'));
  handler(Bluetooth, 'advertisementreceived', (o) => brandOf(o, 'Bluetooth', 'onadvertisementreceived'));
  handler(Bluetooth, 'gattserverdisconnected', (o) => brandOf(o, 'Bluetooth', 'ongattserverdisconnected'));
  handler(Bluetooth, 'characteristicvaluechanged', (o) => brandOf(o, 'Bluetooth', 'oncharacteristicvaluechanged'));
  handler(Bluetooth, 'serviceadded', (o) => brandOf(o, 'Bluetooth', 'onserviceadded'));
  handler(Bluetooth, 'servicechanged', (o) => brandOf(o, 'Bluetooth', 'onservicechanged'));
  handler(Bluetooth, 'serviceremoved', (o) => brandOf(o, 'Bluetooth', 'onserviceremoved'));
  idl(Bluetooth, 'Bluetooth');

  const bluetooth = new Bluetooth(token);
  return {
    bluetooth,
    Bluetooth,
    BluetoothDevice,
    BluetoothRemoteGATTServer,
    BluetoothRemoteGATTService,
    BluetoothRemoteGATTCharacteristic,
    BluetoothRemoteGATTDescriptor,
    BluetoothCharacteristicProperties,
    BluetoothManufacturerDataMap,
    BluetoothServiceDataMap,
    BluetoothAdvertisingEvent,
    ValueEvent,
    BluetoothDataFilter,
    BluetoothManufacturerDataFilter,
    BluetoothServiceDataFilter,
    BluetoothLEScanFilter,
    BluetoothLEScan,
    BluetoothPermissionResult,
    BluetoothLEScanPermissionResult,
    BluetoothUUID,
  };
})
