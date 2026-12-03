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
  const SymbolC = Symbol;
  const WeakMapC = WeakMap;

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
    get source() {
      const st = slotOf(toolStates, this, 'Tool', 'source');
      return native.windowProxyById(st.targetPageId);
    }
    get origin() { return slotOf(toolStates, this, 'Tool', 'origin').origin; }
    get annotations() { return slotOf(toolStates, this, 'Tool', 'annotations').annotations; }
  }
  tag(Tool, 'Tool');
  for (const prop of ['name', 'title', 'description', 'inputSchema', 'outputSchema', 'source', 'origin', 'annotations']) {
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
    constructor(t, doc) {
      if (t !== token) throw illegal('ModelContext');
      super();
      defineProperty(this, SymbolC.toStringTag, { value: 'ModelContext', configurable: true });
      mcStates.set(this, {
        doc,
        tools: new MapC(),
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

    executeTool(tool, inputObject, options = {}) {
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
        const td = toolStates.get(tool);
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

        const completionCb = (resultStr, errorName) => {
          if (settled) return;
          settled = true;
          if (signal && onAbort) {
            signal.removeEventListener('abort', onAbort);
          }
          if (errorName !== null) {
            reject(domErr(errorName, `Tool execution failed with ${errorName}.`));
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
          return PromiseC.reject(domErr(started, `Tool execution failed with ${started}.`));
        }

        const uuid = started;
        if (signal) {
          onAbort = () => {
            if (settled) return;
            settled = true;
            reject(signal.reason);
            native.cancelExecution(uuid);
          };
          addListener.call(signal, 'abort', onAbort, { once: true });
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

    const controller = new AbortControllerC();
    st.localExecutions.set(uuid, { controller });

    let toolPromise;
    try {
      toolPromise = PromiseC.resolve(def.execute(inputObj, { signal: controller.signal }));
    } catch (e) {
      toolPromise = PromiseC.reject(e);
    }

    apply(promiseThen, toolPromise, [
      (v) => {
        if (!st.localExecutions.has(uuid)) return;
        st.localExecutions.delete(uuid);
        let serialized;
        try {
          serialized = jsonStringify(v);
          if (serialized === undefined) throw new TypeErrorC('unserializable');
        } catch (e) {
          onDone(null, 'OperationError');
          return;
        }
        onDone(serialized, null);
      },
      (_r) => {
        if (!st.localExecutions.has(uuid)) return;
        st.localExecutions.delete(uuid);
        onDone(null, 'OperationError');
      },
    ]);

    try {
      native.dispatchTrusted(mc, new ToolActivatedEvent('toolactivated', { toolName: def.name }));
    } catch (e) {}
  };

  const _cancelExecution = (mc, uuid, toolName) => {
    const st = mcStates.get(mc);
    if (!st) return;
    const local = st.localExecutions.get(uuid);
    if (!local) return;
    st.localExecutions.delete(uuid);
    local.controller.abort();
    try {
      native.dispatchTrusted(mc, new ToolCancelEvent('toolcancel', { toolName }));
    } catch (e) {}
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
  };
})
