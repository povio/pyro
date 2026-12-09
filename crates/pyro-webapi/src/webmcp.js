// WebMCP Imperative API (https://webmachinelearning.github.io/webmcp/) for one window realm:
// `ModelContext`, `Tool`, `ToolActivatedEvent`, `ToolCancelEvent`, and per-Document `document.modelContext`.
//
// `native` provides engine hooks:
//   isActive(doc)                                         -> boolean (document is fully active)
//   isAllowed(doc)                                        -> boolean (permissions policy allows "tools")
//   originOf(doc)                                         -> string (serialized origin or "null")
//   isOpaqueOrigin(doc)                                   -> boolean
//   parseTrustworthyOrigin(str)                           -> string | null
//   windowProxyById(pageId)                               -> WindowProxy | null
//   pageIdOf(doc)                                         -> number
//   dispatchTrusted(target, event)                        -> void
//   queueTask(doc, fn)                                    -> void
//   notifyToolChange(doc, exposedOrigins)                 -> void
//   collectTools(doc, fromOrigins)                        -> Array<ExportedTool>
//   startExecution(doc, targetPageId, toolId, name, args, cb) -> number | string (uuid or DOMException name)
//   cancelExecution(uuid)                                 -> void
(function (native, intrinsics) {
  'use strict';
  const O = Object;
  const defineProperty = intrinsics ? intrinsics.defineProperty : O.defineProperty;
  const getOwnPropertyDescriptor = intrinsics ? intrinsics.getOwnPropertyDescriptor : O.getOwnPropertyDescriptor;
  const PromiseC = intrinsics ? intrinsics.Promise : Promise;
  const TypeErrorC = intrinsics ? intrinsics.TypeError : TypeError;
  const StringC = intrinsics ? intrinsics.String : String;
  const DOMExceptionC = DOMException;
  const EventC = (intrinsics && intrinsics.Event) ? intrinsics.Event : Event;
  const EventTargetC = EventTarget;
  const AbortControllerC = AbortController;
  const addListener = EventTargetC.prototype.addEventListener;
  const jsonParse = intrinsics ? intrinsics.jsonParse : JSON.parse;
  const jsonStringify = intrinsics ? intrinsics.jsonStringify : JSON.stringify;
  const promiseThen = intrinsics ? intrinsics.promiseThen : PromiseC.prototype.then;
  const apply = intrinsics ? intrinsics.apply : Reflect.apply;
  const MapC = Map;
  const SetC = Set;
  const SymbolC = Symbol;
  const WeakMapC = WeakMap;
  const WeakSetC = WeakSet;

  const token = SymbolC('pyro');
  const illegal = (name) => new TypeErrorC(`Failed to construct '${name}': Illegal constructor`);
  const domErr = (name, msg) => new DOMExceptionC(msg, name);
  const tag = (C, name) => defineProperty(C.prototype, SymbolC.toStringTag, { value: name, configurable: true });
  const isObj = (v) => v !== null && (typeof v === 'object' || typeof v === 'function');
  const isSignal = (v) => v !== null && typeof v === 'object' && typeof v.aborted === 'boolean' && typeof v.addEventListener === 'function';

  const toUSVString = (v) => {
    const s = StringC(v);
    let out = '';
    for (let i = 0; i < s.length; i++) {
      const c = s.charCodeAt(i);
      if (c >= 0xD800 && c <= 0xDBFF) {
        if (i + 1 < s.length) {
          const d = s.charCodeAt(i + 1);
          if (d >= 0xDC00 && d <= 0xDFFF) {
            out += s[i] + s[i + 1];
            i++;
            continue;
          }
        }
        out += '\uFFFD';
      } else if (c >= 0xDC00 && c <= 0xDFFF) {
        out += '\uFFFD';
      } else {
        out += s[i];
      }
    }
    return out;
  };

  const validToolName = (name) => {
    if (name.length === 0 || name.length > 128) return false;
    for (let i = 0; i < name.length; i++) {
      const c = name.charCodeAt(i);
      const ok = (c >= 48 && c <= 57) || (c >= 65 && c <= 90) || (c >= 97 && c <= 122) || c === 95 || c === 45 || c === 46;
      if (!ok) return false;
    }
    return true;
  };

  const serializeSchema = (schema) => {
    if (schema === undefined) return '';
    if (!isObj(schema)) {
      throw new TypeErrorC('Tool schema must be an object');
    }
    const str = jsonStringify(schema);
    if (str === undefined) {
      throw new TypeErrorC('Failed to serialize tool schema to JSON');
    }
    return str;
  };

  const mcStates = new WeakMapC();
  const toolStates = new WeakMapC();
  const eventStates = new WeakMapC();
  let nextToolId = 1;

  const slotOf = (map, self, iface, prop) => {
    const d = map.get(self);
    if (d === undefined) throw new TypeErrorC(`Failed to read the '${prop}' property from '${iface}': Illegal invocation`);
    return d;
  };

  const enumerable = (C, name) => {
    const d = getOwnPropertyDescriptor(C.prototype, name);
    if (d) {
      d.enumerable = true;
      defineProperty(C.prototype, name, d);
    }
  };

  class ToolActivatedEvent extends EventC {
    constructor(type, eventInitDict = {}) {
      if (arguments.length < 1) {
        throw new TypeErrorC(`Failed to construct 'ToolActivatedEvent': 1 argument required, but only ${arguments.length} present.`);
      }
      if (eventInitDict !== undefined && eventInitDict !== null && !isObj(eventInitDict)) {
        throw new TypeErrorC("Failed to construct 'ToolActivatedEvent': The provided value is not of type 'ToolActivatedEventInit'.");
      }
      super(type, eventInitDict);
      const init = eventInitDict || {};
      const toolName = init.toolName === undefined ? '' : StringC(init.toolName);
      eventStates.set(this, { toolName });
    }
    get toolName() {
      return slotOf(eventStates, this, 'ToolActivatedEvent', 'toolName').toolName;
    }
  }
  tag(ToolActivatedEvent, 'ToolActivatedEvent');
  enumerable(ToolActivatedEvent, 'toolName');

  class ToolCancelEvent extends EventC {
    constructor(type, eventInitDict = {}) {
      if (arguments.length < 1) {
        throw new TypeErrorC(`Failed to construct 'ToolCancelEvent': 1 argument required, but only ${arguments.length} present.`);
      }
      if (eventInitDict !== undefined && eventInitDict !== null && !isObj(eventInitDict)) {
        throw new TypeErrorC("Failed to construct 'ToolCancelEvent': The provided value is not of type 'ToolCancelEventInit'.");
      }
      super(type, eventInitDict);
      const init = eventInitDict || {};
      const toolName = init.toolName === undefined ? '' : StringC(init.toolName);
      eventStates.set(this, { toolName });
    }
    get toolName() {
      return slotOf(eventStates, this, 'ToolCancelEvent', 'toolName').toolName;
    }
  }
  tag(ToolCancelEvent, 'ToolCancelEvent');
  enumerable(ToolCancelEvent, 'toolName');

  class Tool {
    constructor(t, data) {
      if (t !== token) throw illegal('Tool');
      defineProperty(this, SymbolC.toStringTag, { value: 'Tool', configurable: true });
      toolStates.set(this, data);
    }
    get name() { return slotOf(toolStates, this, 'Tool', 'name').name; }
    get title() { return slotOf(toolStates, this, 'Tool', 'title').title; }
    get description() { return slotOf(toolStates, this, 'Tool', 'description').description; }
    get inputSchema() { return slotOf(toolStates, this, 'Tool', 'inputSchema').inputSchema; }
    get outputSchema() { return slotOf(toolStates, this, 'Tool', 'outputSchema').outputSchema; }
    get window() {
      const st = slotOf(toolStates, this, 'Tool', 'window');
      return native.windowProxyById(st.targetPageId, st.callerPageId || 0);
    }
    get origin() { return slotOf(toolStates, this, 'Tool', 'origin').origin; }
    get annotations() { return slotOf(toolStates, this, 'Tool', 'annotations').annotations; }
  }
  tag(Tool, 'Tool');
  native.setToolLookup((obj) => {
    const d = toolStates.get(obj);
    return d ? [d.targetPageId, d.toolId, d.origin, d.name] : null;
  });
  for (const prop of ['name', 'title', 'description', 'inputSchema', 'outputSchema', 'window', 'origin', 'annotations']) {
    enumerable(Tool, prop);
  }

  const unregisterTool = (mc, toolId) => {
    const st = mcStates.get(mc);
    if (!st) return;
    const def = st.tools.get(toolId);
    if (!def) return;
    st.tools.delete(toolId);
    if (!native.isActive(st.doc)) return;
    native.notifyToolChange(st.doc, def.exposedOrigins);
  };

  class ModelContext extends EventTargetC {
    constructor(...args) {
      const [t, doc] = args;
      if (t !== token) throw illegal('ModelContext');
      super();
      defineProperty(this, SymbolC.toStringTag, { value: 'ModelContext', configurable: true });
      mcStates.set(this, {
        doc,
        tools: new MapC(),
        declarativeByForm: new WeakMapC(),
        declarativeForms: [],
        rejectedDuplicates: new WeakSetC(),
        localExecutions: new MapC(),
        readinessCount: 0,
        handlers: {},
        installed: {},
      });
    }

    registerTool(tool, options = {}) {
      try {
        const st = mcStates.get(this);
        if (!st) throw new TypeErrorC("Failed to execute 'registerTool' on 'ModelContext': Illegal invocation");
        if (arguments.length < 1) {
          throw new TypeErrorC("Failed to execute 'registerTool' on 'ModelContext': 1 argument required, but only 0 present.");
        }
        if (!isObj(tool)) {
          throw new TypeErrorC("Failed to execute 'registerTool' on 'ModelContext': parameter 1 is not of type 'ModelContextTool'.");
        }
        if (options !== undefined && options !== null && !isObj(options)) {
          throw new TypeErrorC("Failed to execute 'registerTool' on 'ModelContext': parameter 2 is not of type 'ModelContextRegisterToolOptions'.");
        }

        // Dictionary conversion for ModelContextTool
        if (tool.name === undefined) throw new TypeErrorC("Failed to read 'name' from 'ModelContextTool': Required member is undefined.");
        const name = StringC(tool.name);
        const title = tool.title === undefined ? null : toUSVString(tool.title);
        if (tool.description === undefined) throw new TypeErrorC("Failed to read 'description' from 'ModelContextTool': Required member is undefined.");
        const description = StringC(tool.description);
        const rawInputSchema = tool.inputSchema;
        if (rawInputSchema !== undefined && !isObj(rawInputSchema)) {
          throw new TypeErrorC("Failed to read 'inputSchema' from 'ModelContextTool': Value is not an object.");
        }
        const rawOutputSchema = tool.outputSchema;
        if (rawOutputSchema !== undefined && !isObj(rawOutputSchema)) {
          throw new TypeErrorC("Failed to read 'outputSchema' from 'ModelContextTool': Value is not an object.");
        }
        const execute = tool.execute;
        if (typeof execute !== 'function') {
          throw new TypeErrorC("Failed to read 'execute' from 'ModelContextTool': Required member is not a function.");
        }
        let annotations = null;
        if (tool.annotations !== undefined && tool.annotations !== null) {
          if (!isObj(tool.annotations)) {
            throw new TypeErrorC("Failed to read 'annotations' from 'ModelContextTool': Value is not an object.");
          }
          annotations = {
            readOnlyHint: Boolean(tool.annotations.readOnlyHint),
            untrustedContentHint: Boolean(tool.annotations.untrustedContentHint),
            consequentialHint: Boolean(tool.annotations.consequentialHint),
            debugging: Boolean(tool.annotations.debugging),
          };
        }

        const opts = options || {};
        let signal;
        if (opts.signal !== undefined) {
          if (!isSignal(opts.signal)) {
            throw new TypeErrorC("Failed to read 'signal' from 'ModelContextRegisterToolOptions': Failed to convert value to 'AbortSignal'.");
          }
          signal = opts.signal;
        }
        let rawExposedTo;
        if (opts.exposedTo !== undefined) {
          rawExposedTo = [];
          for (const item of opts.exposedTo) {
            rawExposedTo.push(toUSVString(item));
          }
        }

        // Validation steps
        if (!native.isActive(st.doc)) {
          return PromiseC.reject(domErr('InvalidStateError', 'Document is not fully active.'));
        }
        if (!native.isAllowed(st.doc)) {
          return PromiseC.reject(domErr('NotAllowedError', 'WebMCP is not allowed by permissions policy.'));
        }
        for (const existing of st.tools.values()) {
          if (existing.name === name) {
            return PromiseC.reject(domErr('InvalidStateError', `Tool '${name}' is already registered.`));
          }
        }
        if (!validToolName(name)) {
          return PromiseC.reject(domErr('InvalidStateError', `Invalid tool name '${name}'.`));
        }
        if (description === '') {
          return PromiseC.reject(domErr('InvalidStateError', 'Tool description must not be empty.'));
        }

        const inputSchemaStr = serializeSchema(rawInputSchema);
        const outputSchemaStr = serializeSchema(rawOutputSchema);

        // Re-check fully active and duplicate name after schema serialization (which may run script).
        if (!native.isActive(st.doc)) {
          return PromiseC.reject(domErr('InvalidStateError', 'Document is no longer fully active.'));
        }
        for (const existing of st.tools.values()) {
          if (existing.name === name) {
            return PromiseC.reject(domErr('InvalidStateError', `Tool '${name}' is already registered.`));
          }
        }

        if (signal && signal.aborted) {
          return PromiseC.reject(signal.reason);
        }

        const exposedOrigins = [];
        if (rawExposedTo !== undefined) {
          for (const originStr of rawExposedTo) {
            const parsed = native.parseTrustworthyOrigin(originStr);
            if (parsed === null) {
              return PromiseC.reject(domErr('SecurityError', `Origin '${originStr}' is not a valid potentially trustworthy origin.`));
            }
            exposedOrigins.push(parsed);
          }
        }

        let resolve, reject;
        const promise = new PromiseC((res, rej) => { resolve = res; reject = rej; });
        const toolId = nextToolId++;

        if (signal) {
          addListener.call(signal, 'abort', () => {
            unregisterTool(this, toolId);
            reject(signal.reason);
          }, { once: true });
        }

        st.tools.set(toolId, {
          toolId,
          name,
          title,
          description,
          inputSchemaStr,
          outputSchemaStr,
          execute,
          annotations,
          exposedOrigins,
        });

        native.notifyToolChange(st.doc, exposedOrigins);
        native.queueTask(st.doc, () => resolve(undefined));
        return promise;
      } catch (e) {
        return PromiseC.reject(e);
      }
    }

    waitForToolsUntil(promise) {
      const st = mcStates.get(this);
      if (!st) throw new TypeErrorC("Failed to execute 'waitForToolsUntil' on 'ModelContext': Illegal invocation");
      if (arguments.length < 1) {
        throw new TypeErrorC("Failed to execute 'waitForToolsUntil' on 'ModelContext': 1 argument required, but only 0 present.");
      }
      if (!native.isActive(st.doc)) {
        throw domErr('InvalidStateError', 'Document is not fully active.');
      }
      if (!native.isAllowed(st.doc)) {
        throw domErr('NotAllowedError', 'WebMCP is not allowed by permissions policy.');
      }
      st.readinessCount++;
      let released = false;
      const release = () => {
        if (released) return;
        released = true;
        st.readinessCount--;
      };
      apply(promiseThen, PromiseC.resolve(promise), [release, release]);
    }

    getTools(options = {}) {
      try {
        const st = mcStates.get(this);
        if (!st) throw new TypeErrorC("Failed to execute 'getTools' on 'ModelContext': Illegal invocation");
        if (options !== undefined && options !== null && !isObj(options)) {
          throw new TypeErrorC("Failed to execute 'getTools' on 'ModelContext': parameter 1 is not of type 'ModelContextGetToolOptions'.");
        }
        const opts = options || {};
        const fromOrigins = [];
        if (opts.fromOrigins !== undefined) {
          for (const item of opts.fromOrigins) {
            const originStr = toUSVString(item);
            const parsed = native.parseTrustworthyOrigin(originStr);
            if (parsed === null) {
              return PromiseC.reject(domErr('SecurityError', `Origin '${originStr}' is not a valid potentially trustworthy origin.`));
            }
            fromOrigins.push(parsed);
          }
        }
        if (!native.isActive(st.doc)) {
          return PromiseC.reject(domErr('InvalidStateError', 'Document is not fully active.'));
        }
        if (!native.isAllowed(st.doc)) {
          return PromiseC.reject(domErr('NotAllowedError', 'WebMCP is not allowed by permissions policy.'));
        }

        let resolve;
        const promise = new PromiseC((res) => { resolve = res; });
        const callerPageId = native.entryPageId();
        const rawTools = native.collectTools(st.doc, fromOrigins);
        native.queueTask(st.doc, () => {
          const tools = [];
          for (const raw of rawTools) {
            const inputSchema = raw.inputSchemaStr !== '' ? jsonParse(raw.inputSchemaStr) : null;
            const outputSchema = raw.outputSchemaStr !== '' ? jsonParse(raw.outputSchemaStr) : null;
            const annotations = raw.annotations ? {
              readOnlyHint: raw.annotations.readOnlyHint,
              untrustedContentHint: raw.annotations.untrustedContentHint,
              consequentialHint: raw.annotations.consequentialHint,
              debugging: raw.annotations.debugging,
            } : null;
            tools.push(new Tool(token, {
              toolId: raw.toolId,
              name: raw.name,
              title: raw.title !== null ? raw.title : '',
              description: raw.description,
              inputSchema,
              outputSchema,
              targetPageId: raw.targetPageId,
              callerPageId,
              origin: raw.origin,
              annotations,
            }));
          }
          tools.sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
          resolve(tools);
        });
        return promise;
      } catch (e) {
        return PromiseC.reject(e);
      }
    }

    executeTool(tool, inputObject = undefined, options = {}) {
      try {
        const st = mcStates.get(this);
        if (!st) throw new TypeErrorC("Failed to execute 'executeTool' on 'ModelContext': Illegal invocation");
        if (arguments.length < 1) {
          throw new TypeErrorC("Failed to execute 'executeTool' on 'ModelContext': 1 argument required, but only 0 present.");
        }
        if (!native.isActive(st.doc)) {
          return PromiseC.reject(domErr('InvalidStateError', 'Document is not fully active.'));
        }
        if (!native.isAllowed(st.doc)) {
          return PromiseC.reject(domErr('NotAllowedError', 'WebMCP is not allowed by permissions policy.'));
        }
        const td = toolStates.get(tool) || native.getToolData(tool);
        if (!td) {
          return PromiseC.reject(new TypeErrorC("Failed to execute 'executeTool' on 'ModelContext': parameter 1 is not of type 'Tool'."));
        }
        if (td.origin === 'null') {
          return PromiseC.reject(domErr('NotSupportedError', 'Cannot execute tools from an opaque origin.'));
        }

        const inputObj = inputObject === undefined ? {} : inputObject;
        if (!isObj(inputObj)) {
          return PromiseC.reject(new TypeErrorC("Failed to execute 'executeTool' on 'ModelContext': parameter 2 is not an object."));
        }
        const inputArgs = jsonStringify(inputObj);
        if (inputArgs === undefined) {
          return PromiseC.reject(new TypeErrorC('Failed to serialize inputObject to JSON.'));
        }

        if (options !== undefined && options !== null && !isObj(options)) {
          throw new TypeErrorC("Failed to execute 'executeTool' on 'ModelContext': parameter 3 is not of type 'ModelContextExecuteToolOptions'.");
        }
        const opts = options || {};
        let signal;
        if (opts.signal !== undefined) {
          if (!isSignal(opts.signal)) {
            throw new TypeErrorC("Failed to read 'signal' from 'ModelContextExecuteToolOptions': Failed to convert value to 'AbortSignal'.");
          }
          signal = opts.signal;
        }
        if (signal && signal.aborted) {
          return PromiseC.reject(signal.reason);
        }

        let resolve, reject;
        const promise = new PromiseC((res, rej) => { resolve = res; reject = rej; });
        let settled = false;
        let onAbort = null;
        let uuid = null;
        let pendingCancel = false;

        if (signal) {
          onAbort = () => {
            if (settled) return;
            settled = true;
            reject(signal.reason);
            if (uuid !== null) {
              native.cancelExecution(uuid);
            } else {
              pendingCancel = true;
            }
          };
          addListener.call(signal, 'abort', onAbort, { once: true });
        }

        const completionCb = (resultStr, errorName) => {
          if (settled) return;
          settled = true;
          if (signal && onAbort) {
            signal.removeEventListener('abort', onAbort);
          }
          if (errorName !== null) {
            reject(domErr(errorName, `Tool execution failed with ${errorName}.`));
          } else if (resultStr === '__undefined__') {
            resolve(undefined);
          } else if (resultStr === null) {
            resolve(null);
          } else {
            resolve(resultStr);
          }
        };

        const started = native.startExecution(
          st.doc,
          td.targetPageId,
          td.toolId,
          td.name,
          inputArgs,
          completionCb
        );

        if (typeof started === 'string') {
          if (signal && onAbort) {
            signal.removeEventListener('abort', onAbort);
          }
          return PromiseC.reject(domErr(started, `Tool execution failed with ${started}.`));
        }

        uuid = started;
        if (pendingCancel) {
          native.cancelExecution(uuid);
        }

        return promise;
      } catch (e) {
        return PromiseC.reject(e);
      }
    }
  }
  tag(ModelContext, 'ModelContext');
  for (const name of ['registerTool', 'waitForToolsUntil', 'getTools', 'executeTool']) {
    enumerable(ModelContext, name);
  }
  for (const type of ['toolchange', 'toolactivated', 'toolcancel']) {
    const name = 'on' + type;
    const d = getOwnPropertyDescriptor({
      get [name]() {
        return slotOf(mcStates, this, 'ModelContext', name).handlers[type] ?? null;
      },
      set [name](v) {
        const st = slotOf(mcStates, this, 'ModelContext', name);
        st.handlers[type] = typeof v === 'function' || (v !== null && typeof v === 'object') ? v : null;
        if (st.handlers[type] !== null && !st.installed[type]) {
          st.installed[type] = true;
          addListener.call(this, type, (e) => {
            const h = st.handlers[type];
            if (typeof h === 'function') h.call(this, e);
          });
        }
      },
    }, name);
    d.enumerable = true;
    defineProperty(ModelContext.prototype, name, d);
  }

  const createModelContext = (doc) => new ModelContext(token, doc);

  const _fireToolChange = (mc) => {
    const st = mcStates.get(mc);
    if (!st || !native.isActive(st.doc)) return;
    try {
      native.dispatchTrusted(mc, new EventC('toolchange'));
    } catch (e) {}
  };

  const _exportTools = (mc) => {
    const st = mcStates.get(mc);
    if (!st) return [];
    const targetPageId = native.pageIdOf(st.doc);
    const origin = native.originOf(st.doc);
    const out = [];
    for (const def of st.tools.values()) {
      out.push({
        toolId: def.toolId,
        name: def.name,
        title: def.title,
        description: def.description,
        inputSchemaStr: def.inputSchemaStr,
        outputSchemaStr: def.outputSchemaStr,
        targetPageId,
        origin,
        annotations: def.annotations,
        exposedOrigins: def.exposedOrigins,
      });
    }
    return out;
  };

  const _hasExposedTool = (mc, toolId, callerOrigin) => {
    const st = mcStates.get(mc);
    if (!st) return false;
    const def = st.tools.get(toolId);
    if (!def) return false;
    const targetOrigin = native.originOf(st.doc);
    if (targetOrigin === callerOrigin) return true;
    return def.exposedOrigins.includes(callerOrigin);
  };

  const buildDeclarativeSchema = (form) => {
    const properties = {};
    const required = [];
    const seenRadio = new MapC();
    const els = form.elements;
    for (let i = 0; i < els.length; i++) {
      const el = els[i];
      const tagName = (el.tagName || '').toLowerCase();
      if (tagName !== 'input' && tagName !== 'select' && tagName !== 'textarea') continue;
      const name = el.getAttribute('name');
      if (!name) continue;
      const type = tagName === 'input' ? (el.type || 'text').toLowerCase() : tagName;
      if (type === 'submit' || type === 'reset' || type === 'button' || type === 'image' || type === 'hidden') continue;
      const desc = el.getAttribute('toolparamdescription');
      if (type === 'radio') {
        let entry = seenRadio.get(name);
        if (!entry) {
          entry = { type: 'string', enum: [] };
          seenRadio.set(name, entry);
          properties[name] = entry;
        }
        entry.enum.push(el.value || 'on');
        if (desc && !entry.description) entry.description = desc;
        if (el.hasAttribute('required') && !required.includes(name)) required.push(name);
        continue;
      }
      let prop;
      if (tagName === 'select') {
        if (el.multiple) {
          prop = { type: 'array', items: { type: 'string' } };
        } else {
          prop = { type: 'string' };
        }
      } else if (type === 'checkbox') {
        prop = { type: 'boolean' };
      } else if (type === 'number') {
        prop = { type: 'number', multipleOf: 1 };
      } else {
        prop = { type: 'string' };
      }
      if (desc) prop.description = desc;
      properties[name] = prop;
      if (el.hasAttribute('required') && !required.includes(name)) required.push(name);
    }
    return jsonStringify({ type: 'object', properties, required });
  };

  const findFormSubmitButton = (form) => {
    const els = form.elements;
    for (let i = 0; i < els.length; i++) {
      const el = els[i];
      const tagName = (el.tagName || '').toLowerCase();
      if (tagName === 'button') {
        const typeAttr = (el.getAttribute('type') || 'submit').toLowerCase();
        if (typeAttr === 'submit') return el;
      } else if (tagName === 'input') {
        const t = (el.type || '').toLowerCase();
        if (t === 'submit' || t === 'image') return el;
      }
    }
    return null;
  };

  const _clearRejectedForm = (mc, form) => {
    const st = mcStates.get(mc);
    if (st && form) st.rejectedDuplicates.delete(form);
  };

  const _syncDeclarativeTools = (mc) => {
    const st = mcStates.get(mc);
    if (!st) return;
    if (!native.isActive(st.doc) || !native.isAllowed(st.doc) || !native.scriptingEnabled(st.doc)) {
      let removed = false;
      for (const form of st.declarativeForms) {
        const prev = st.declarativeByForm.get(form);
        if (prev && st.tools.has(prev.toolId)) {
          st.tools.delete(prev.toolId);
          st.declarativeByForm.delete(form);
          removed = true;
        }
      }
      st.declarativeForms = [];
      if (removed && native.isActive(st.doc)) {
        native.notifyToolChange(st.doc, []);
      }
      return;
    }

    let changed = false;
    const claimedImperative = new MapC();
    for (const def of st.tools.values()) {
      if (!def.isDeclarative) {
        claimedImperative.set(def.name, def.toolId);
      }
    }

    const forms = st.doc.querySelectorAll('form[toolname][tooldescription]');
    const validForms = [];
    const seenNames = new MapC();

    // First remove declarative tools whose form disappeared, lost attributes, or was adopted elsewhere.
    for (const oldForm of st.declarativeForms) {
      const prev = st.declarativeByForm.get(oldForm);
      if (!prev) continue;
      const stillInDoc = oldForm.isConnected && oldForm.ownerDocument === st.doc;
      const name = stillInDoc ? (oldForm.getAttribute('toolname') || '') : '';
      const desc = stillInDoc ? (oldForm.getAttribute('tooldescription') || '') : '';
      if (!stillInDoc || !validToolName(name) || desc === '' || claimedImperative.has(name)) {
        if (st.tools.get(prev.toolId) === prev) {
          st.tools.delete(prev.toolId);
          changed = true;
        }
        st.declarativeByForm.delete(oldForm);
      }
    }

    // Re-evaluate all candidate forms in tree order.
    const nextForms = [];
    for (let i = 0; i < forms.length; i++) {
      const form = forms[i];
      const name = form.getAttribute('toolname') || '';
      const description = form.getAttribute('tooldescription') || '';
      if (!validToolName(name) || description === '') {
        st.rejectedDuplicates.delete(form);
        continue;
      }
      if (st.rejectedDuplicates.has(form)) {
        continue;
      }
      if (claimedImperative.has(name) || seenNames.has(name)) {
        const prev = st.declarativeByForm.get(form);
        if (prev) {
          if (st.tools.get(prev.toolId) === prev) {
            st.tools.delete(prev.toolId);
            changed = true;
          }
          st.declarativeByForm.delete(form);
        } else {
          st.rejectedDuplicates.add(form);
        }
        continue;
      }
      seenNames.set(name, form);
      validForms.push(form);

      const titleAttr = form.getAttribute('tooltitle');
      const title = titleAttr !== null ? toUSVString(titleAttr) : '';
      const autosubmit = form.hasAttribute('toolautosubmit');
      const inputSchemaStr = buildDeclarativeSchema(form);

      // If another declarative form previously held this name, remove it cleanly first.
      for (const [tid, def] of st.tools.entries()) {
        if (def.isDeclarative && def.name === name && def.form !== form) {
          st.tools.delete(tid);
          st.declarativeByForm.delete(def.form);
          changed = true;
        }
      }

      const prev = st.declarativeByForm.get(form);
      if (prev) {
        if (
          prev.name !== name ||
          prev.title !== title ||
          prev.description !== description ||
          prev.inputSchemaStr !== inputSchemaStr ||
          prev.autosubmit !== autosubmit
        ) {
          prev.name = name;
          prev.title = title;
          prev.description = description;
          prev.inputSchemaStr = inputSchemaStr;
          prev.autosubmit = autosubmit;
          changed = true;
        }
      } else {
        const toolId = nextToolId++;
        const def = {
          toolId,
          name,
          title,
          description,
          inputSchemaStr,
          outputSchemaStr: '',
          execute: null,
          annotations: null,
          exposedOrigins: [],
          isDeclarative: true,
          form,
          autosubmit,
        };
        st.tools.set(toolId, def);
        st.declarativeByForm.set(form, def);
        changed = true;
      }
      nextForms.push(form);
    }

    st.declarativeForms = nextForms;
    if (changed) {
      native.notifyToolChange(st.doc, []);
    }
  };

  const _handleRespondWith = (mc, uuid, value) => {
    const st = mcStates.get(mc);
    if (!st) return;
    let p;
    try {
      p = PromiseC.resolve(value);
    } catch (e) {
      native.completeLocalExecution(uuid, null, 'OperationError');
      return;
    }
    apply(promiseThen, p, [
      (v) => {
        st.localExecutions.delete(uuid);
        if (v === undefined) {
          native.completeLocalExecution(uuid, '__undefined__', null);
          return;
        }
        let serialized;
        try {
          if (typeof v === 'string') {
            serialized = v;
          } else {
            serialized = jsonStringify(v);
            if (serialized === undefined) throw new TypeErrorC('unserializable');
          }
        } catch (e) {
          native.completeLocalExecution(uuid, null, 'OperationError');
          return;
        }
        native.completeLocalExecution(uuid, serialized, null);
      },
      (_r) => {
        st.localExecutions.delete(uuid);
        native.completeLocalExecution(uuid, null, 'OperationError');
      },
    ]);
  };

  const invokeDeclarativeTool = (mc, st, def, inputObj, uuid, onDone) => {
    const form = def.form;
    if (!form || !form.isConnected || form.ownerDocument !== st.doc) {
      onDone(null, 'NotFoundError');
      return;
    }

    const controlsByName = new MapC();
    const els = form.elements;
    for (let i = 0; i < els.length; i++) {
      const el = els[i];
      const tagName = (el.tagName || '').toLowerCase();
      if (tagName !== 'input' && tagName !== 'select' && tagName !== 'textarea') continue;
      const name = el.getAttribute('name');
      if (!name) continue;
      const type = tagName === 'input' ? (el.type || 'text').toLowerCase() : tagName;
      if (type === 'submit' || type === 'reset' || type === 'button' || type === 'image' || type === 'hidden') continue;
      let list = controlsByName.get(name);
      if (!list) {
        list = [];
        controlsByName.set(name, list);
      }
      list.push(el);
    }

    // Validate all provided parameters exist and match valid option values.
    const keys = O.keys(inputObj);
    for (const key of keys) {
      const list = controlsByName.get(key);
      if (!list || list.length === 0) {
        onDone(null, 'DataError');
        return;
      }
      const val = inputObj[key];
      const first = list[0];
      const tagName = (first.tagName || '').toLowerCase();
      if (tagName === 'select') {
        if (first.multiple) {
          if (!Array.isArray(val)) {
            onDone(null, 'DataError');
            return;
          }
          const validVals = new Set();
          for (let i = 0; i < first.options.length; i++) validVals.add(first.options[i].value);
          for (const item of val) {
            if (!validVals.has(StringC(item))) {
              onDone(null, 'DataError');
              return;
            }
          }
        } else {
          const s = StringC(val);
          let found = false;
          for (let i = 0; i < first.options.length; i++) {
            if (first.options[i].value === s) {
              found = true;
              break;
            }
          }
          if (!found) {
            onDone(null, 'DataError');
            return;
          }
        }
      }
    }

    const submitButton = findFormSubmitButton(form);
    const autosubmit = form.hasAttribute('toolautosubmit');
    if (!autosubmit && !submitButton) {
      onDone(null, 'OperationError');
      return;
    }

    // Populate controls & fire input/change events where value changed.
    for (const key of keys) {
      const list = controlsByName.get(key);
      const val = inputObj[key];
      const first = list[0];
      const tagName = (first.tagName || '').toLowerCase();
      const type = tagName === 'input' ? (first.type || 'text').toLowerCase() : tagName;

      if (type === 'radio') {
        const targetVal = StringC(val);
        for (const r of list) {
          const shouldCheck = r.value === targetVal;
          if (shouldCheck && !r.checked) {
            r.checked = true;
            native.dispatchTrusted(r, new EventC('input', { bubbles: true, composed: true }));
            native.dispatchTrusted(r, new EventC('change', { bubbles: true }));
          } else if (!shouldCheck && r.checked) {
            r.checked = false;
          }
        }
      } else if (type === 'checkbox') {
        let nextChecked;
        if (typeof val === 'boolean') nextChecked = val;
        else if (typeof val === 'number') nextChecked = val !== 0;
        else {
          const s = StringC(val).toLowerCase();
          nextChecked = s !== 'false' && s !== '0' && s !== '';
        }
        if (first.checked !== nextChecked) {
          first.checked = nextChecked;
          native.dispatchTrusted(first, new EventC('input', { bubbles: true, composed: true }));
          native.dispatchTrusted(first, new EventC('change', { bubbles: true }));
        }
      } else if (tagName === 'select' && first.multiple) {
        const wanted = new SetC(val.map((x) => StringC(x)));
        let changedSelect = false;
        for (let i = 0; i < first.options.length; i++) {
          const opt = first.options[i];
          const nextSel = wanted.has(opt.value);
          if (opt.selected !== nextSel) {
            opt.selected = nextSel;
            changedSelect = true;
          }
        }
        if (changedSelect) {
          native.dispatchTrusted(first, new EventC('input', { bubbles: true, composed: true }));
          native.dispatchTrusted(first, new EventC('change', { bubbles: true }));
        }
      } else {
        const nextStr = StringC(val);
        if (first.value !== nextStr) {
          first.value = nextStr;
          native.dispatchTrusted(first, new EventC('input', { bubbles: true, composed: true }));
          native.dispatchTrusted(first, new EventC('change', { bubbles: true }));
        }
      }
      if (!native.isActive(st.doc) || !form.isConnected) {
        onDone(null, 'AbortError');
        return;
      }
    }

    const controller = new AbortControllerC();
    st.localExecutions.set(uuid, { controller, isDeclarative: true, form, submitButton });

    native.setToolActive(form, submitButton, true);
    if (native.isActive(st.doc)) {
      try {
        native.dispatchTrusted(mc, new ToolActivatedEvent('toolactivated', { toolName: def.name }));
      } catch (e) {}
    }
    if (!native.isActive(st.doc) || !form.isConnected) {
      st.localExecutions.delete(uuid);
      native.setToolActive(form, submitButton, false);
      onDone(null, 'AbortError');
      return;
    }

    if (!form.noValidate && !form.checkValidity()) {
      st.localExecutions.delete(uuid);
      native.setToolActive(form, submitButton, false);
      onDone(null, 'OperationError');
      return;
    }

    native.registerFormExecution(form, submitButton, uuid, autosubmit);
    if (autosubmit) {
      native.agentSubmitForm(form, submitButton);
    } else if (submitButton && typeof submitButton.focus === 'function') {
      submitButton.focus();
    }
  };

  const _invokeTool = (mc, toolId, inputArgs, uuid, onDone) => {
    const st = mcStates.get(mc);
    if (!st) {
      onDone(null, 'NotFoundError');
      return;
    }
    const def = st.tools.get(toolId);
    if (!def) {
      onDone(null, 'NotFoundError');
      return;
    }
    let inputObj;
    try {
      inputObj = jsonParse(inputArgs);
    } catch (e) {
      onDone(null, 'DataError');
      return;
    }
    if (!isObj(inputObj)) {
      onDone(null, 'DataError');
      return;
    }

    if (def.isDeclarative) {
      invokeDeclarativeTool(mc, st, def, inputObj, uuid, onDone);
      return;
    }

    const controller = new AbortControllerC();
    st.localExecutions.set(uuid, { controller });

    let toolPromise;
    try {
      toolPromise = PromiseC.resolve(def.execute(inputObj, { signal: controller.signal }));
    } catch (e) {
      toolPromise = PromiseC.reject(e);
    }

    if (!native.isActive(st.doc)) {
      st.localExecutions.delete(uuid);
      onDone(null, 'AbortError');
      return;
    }

    apply(promiseThen, toolPromise, [
      (v) => {
        if (!st.localExecutions.has(uuid)) return;
        st.localExecutions.delete(uuid);
        if (!native.isActive(st.doc)) {
          onDone(null, 'AbortError');
          return;
        }
        if (v === undefined) {
          onDone('__undefined__', null);
          return;
        }
        let serialized;
        try {
          if (typeof v === 'string') {
            serialized = v;
          } else {
            serialized = jsonStringify(v);
            if (serialized === undefined) throw new TypeErrorC('unserializable');
          }
        } catch (e) {
          onDone(null, 'OperationError');
          return;
        }
        onDone(serialized, null);
      },
      (_r) => {
        if (!st.localExecutions.has(uuid)) return;
        st.localExecutions.delete(uuid);
        if (!native.isActive(st.doc)) {
          onDone(null, 'AbortError');
          return;
        }
        onDone(null, 'OperationError');
      },
    ]);

    if (native.isActive(st.doc)) {
      try {
        native.dispatchTrusted(mc, new ToolActivatedEvent('toolactivated', { toolName: def.name }));
      } catch (e) {}
    }
  };

  const _cancelExecution = (mc, uuid, toolName) => {
    const st = mcStates.get(mc);
    if (!st) return;
    const local = st.localExecutions.get(uuid);
    if (!local) return;
    st.localExecutions.delete(uuid);
    if (local.isDeclarative) {
      native.clearFormExecution(uuid);
    } else {
      local.controller.abort();
    }
    if (native.isActive(st.doc)) {
      try {
        native.dispatchTrusted(mc, new ToolCancelEvent('toolcancel', { toolName }));
      } catch (e) {}
    }
  };

  return {
    ModelContext,
    Tool,
    ToolActivatedEvent,
    ToolCancelEvent,
    createModelContext,
    _fireToolChange,
    _exportTools,
    _hasExposedTool,
    _invokeTool,
    _cancelExecution,
    _syncDeclarativeTools,
    _clearRejectedForm,
    _handleRespondWith,
  };
})
