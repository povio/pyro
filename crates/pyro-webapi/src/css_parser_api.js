// CSS Parser API (https://wicg.github.io/css-parser-api/), built lazily on first access
// (css_parser_api.rs): CSSParserRule / CSSParserValue hierarchies and CSS.parse* methods.
((_natives, I) => {
  'use strict';
  const TE = I.TypeError;
  const Str = I.String;
  const {
    defineProperty,
    getOwnPropertyDescriptor,
    getOwnPropertyNames,
    freeze,
    symbolToStringTag,
    symbolIterator,
    promiseResolve,
    promiseReject,
    apply,
    arrayJoin,
  } = I;
  const ILLEGAL = Symbol('illegal');

  const toFrozen = (seq, what, allowNull = false) => {
    if (seq === undefined || seq === null) {
      if (allowNull) return null;
      return freeze([]);
    }
    const iter = seq[symbolIterator];
    if (typeof seq !== 'object' || typeof iter !== 'function') {
      throw new TE(`Failed to ${what}: The provided value cannot be converted to a sequence.`);
    }
    const arr = [];
    for (const item of seq) {
      arr[arr.length] = item;
    }
    return freeze(arr);
  };

  const toTokenList = (seq, what) => {
    const raw = toFrozen(seq, what, false);
    const out = [];
    for (let i = 0; i < raw.length; i++) {
      const item = raw[i];
      out[i] = typeof item === 'object' && item !== null ? item : Str(item);
    }
    return freeze(out);
  };

  const toArgMatrix = (seq, what) => {
    const outer = toFrozen(seq, what, false);
    const out = [];
    for (let i = 0; i < outer.length; i++) {
      out[i] = toTokenList(outer[i], what);
    }
    return freeze(out);
  };

  const joinParts = (arr, sep) => apply(arrayJoin, arr, [sep]);
  const serializeTokens = (tokens) => joinParts(tokens.map((t) => Str(t)), '');

  class CSSParserRule {
    constructor(...args) {
      if (args[0] !== ILLEGAL) throw new TE('Illegal constructor');
    }
  }

  class CSSParserValue {
    constructor(...args) {
      if (args[0] !== ILLEGAL) throw new TE('Illegal constructor');
    }
  }

  class CSSParserBlock extends CSSParserValue {
    #name;
    #body;
    constructor(name, body) {
      if (arguments.length < 2) {
        throw new TE(`Failed to construct 'CSSParserBlock': 2 arguments required, but only ${arguments.length} present.`);
      }
      super(ILLEGAL);
      this.#name = Str(name);
      this.#body = toTokenList(body, "construct 'CSSParserBlock'");
    }
    get name() { return this.#name; }
    get body() { return this.#body; }
    toString() {
      const n = this.#name;
      const open = n.length >= 1 ? n[0] : '(';
      const close = n.length >= 2 ? n[1] : ')';
      return `${open}${serializeTokens(this.#body)}${close}`;
    }
  }

  class CSSParserFunction extends CSSParserValue {
    #name;
    #args;
    constructor(name, args) {
      if (arguments.length < 2) {
        throw new TE(`Failed to construct 'CSSParserFunction': 2 arguments required, but only ${arguments.length} present.`);
      }
      super(ILLEGAL);
      this.#name = Str(name);
      this.#args = toArgMatrix(args, "construct 'CSSParserFunction'");
    }
    get name() { return this.#name; }
    get args() { return this.#args; }
    toString() {
      const rendered = [];
      for (let i = 0; i < this.#args.length; i++) {
        rendered[i] = serializeTokens(this.#args[i]);
      }
      return `${this.#name}(${joinParts(rendered, ', ')})`;
    }
  }

  class CSSParserAtRule extends CSSParserRule {
    #name;
    #prelude;
    #body;
    constructor(name, prelude, body = undefined) {
      if (arguments.length < 2) {
        throw new TE(`Failed to construct 'CSSParserAtRule': 2 arguments required, but only ${arguments.length} present.`);
      }
      super(ILLEGAL);
      this.#name = Str(name);
      this.#prelude = toTokenList(prelude, "construct 'CSSParserAtRule'");
      this.#body = body === undefined || body === null ? null : toFrozen(body, "construct 'CSSParserAtRule'", true);
    }
    get name() { return this.#name; }
    get prelude() { return this.#prelude; }
    get body() { return this.#body; }
    toString() {
      const pre = serializeTokens(this.#prelude);
      const head = pre ? `@${this.#name} ${pre}` : `@${this.#name}`;
      if (this.#body === null) return `${head};`;
      return `${head} { ${joinParts(this.#body.map((r) => Str(r)), ' ')} }`;
    }
  }

  class CSSParserQualifiedRule extends CSSParserRule {
    #prelude;
    #body;
    constructor(prelude, body = undefined) {
      if (arguments.length < 1) {
        throw new TE(`Failed to construct 'CSSParserQualifiedRule': 1 argument required, but only ${arguments.length} present.`);
      }
      super(ILLEGAL);
      this.#prelude = toTokenList(prelude, "construct 'CSSParserQualifiedRule'");
      this.#body = body === undefined || body === null ? freeze([]) : toFrozen(body, "construct 'CSSParserQualifiedRule'", false);
    }
    get prelude() { return this.#prelude; }
    get body() { return this.#body; }
    toString() {
      return `${serializeTokens(this.#prelude)} { ${joinParts(this.#body.map((r) => Str(r)), ' ')} }`;
    }
  }

  class CSSParserDeclaration extends CSSParserRule {
    #name;
    #body;
    constructor(name, body = undefined) {
      if (arguments.length < 1) {
        throw new TE(`Failed to construct 'CSSParserDeclaration': 1 argument required, but only ${arguments.length} present.`);
      }
      super(ILLEGAL);
      this.#name = Str(name);
      this.#body = toTokenList(body ?? [], "construct 'CSSParserDeclaration'");
    }
    get name() { return this.#name; }
    get body() { return this.#body; }
    toString() {
      return `${this.#name}: ${serializeTokens(this.#body)};`;
    }
  }

  // Minimal CSS component-value & rule parser for CSS.parse*.
  const matchOpenClose = { '(': ')', '[': ']', '{': '}' };
  const parseComponentValues = (src, pos = 0, stopAt = null) => {
    const out = [];
    let i = pos;
    while (i < src.length) {
      const ch = src[i];
      if (stopAt && ch === stopAt) {
        i++;
        break;
      }
      if (ch === '/' && src[i + 1] === '*') {
        const end = src.indexOf('*/', i + 2);
        i = end < 0 ? src.length : end + 2;
        continue;
      }
      if (ch === '"' || ch === "'") {
        let j = i + 1;
        while (j < src.length && src[j] !== ch) {
          j += src[j] === '\\' ? 2 : 1;
        }
        if (j < src.length) j++;
        out[out.length] = src.slice(i, j);
        i = j;
        continue;
      }
      if (ch in matchOpenClose) {
        const [inner, next] = parseComponentValues(src, i + 1, matchOpenClose[ch]);
        out[out.length] = new CSSParserBlock(ch + matchOpenClose[ch], inner);
        i = next;
        continue;
      }
      if (/[A-Za-z_-]/.test(ch)) {
        let j = i + 1;
        while (j < src.length && /[A-Za-z0-9_-]/.test(src[j])) j++;
        if (src[j] === '(') {
          const name = src.slice(i, j);
          const [raw, next] = parseComponentValues(src, j + 1, ')');
          const args = [[]];
          for (const tok of raw) {
            if (tok === ',') args[args.length] = [];
            else args[args.length - 1][args[args.length - 1].length] = tok;
          }
          out[out.length] = new CSSParserFunction(name, args);
          i = next;
          continue;
        }
        out[out.length] = src.slice(i, j);
        i = j;
        continue;
      }
      if (/\s/.test(ch)) {
        let j = i + 1;
        while (j < src.length && /\s/.test(src[j])) j++;
        out[out.length] = ' ';
        i = j;
        continue;
      }
      out[out.length] = ch;
      i++;
    }
    return [out, i];
  };

  const splitCommaValues = (tokens) => {
    const groups = [[]];
    for (const tok of tokens) {
      if (tok === ',') groups[groups.length] = [];
      else groups[groups.length - 1][groups[groups.length - 1].length] = tok;
    }
    return groups;
  };

  const parseValueListImpl = (css) => parseComponentValues(Str(css))[0].filter((t, i, a) => !(t === ' ' && (i === 0 || i === a.length - 1)));
  const parseDeclarationImpl = (css) => {
    const s = Str(css);
    const colon = s.indexOf(':');
    const name = (colon < 0 ? s : s.slice(0, colon)).trim();
    const rest = colon < 0 ? '' : s.slice(colon + 1);
    return new CSSParserDeclaration(name, parseValueListImpl(rest));
  };

  const parseDeclListImpl = (css) => {
    const s = Str(css);
    const decls = [];
    for (const chunk of s.split(';')) {
      const trimmed = chunk.trim();
      if (trimmed) decls[decls.length] = parseDeclarationImpl(trimmed);
    }
    return decls;
  };

  const parseRuleListImpl = (css) => {
    const s = Str(css);
    const rules = [];
    let i = 0;
    while (i < s.length) {
      while (i < s.length && /\s/.test(s[i])) i++;
      if (i >= s.length) break;
      let brace = s.indexOf('{', i);
      let semi = s.indexOf(';', i);
      if (s[i] === '@' && (brace < 0 || (semi >= 0 && semi < brace))) {
        const end = semi < 0 ? s.length : semi;
        const head = s.slice(i + 1, end).trim();
        const sp = head.search(/\s/);
        const name = sp < 0 ? head : head.slice(0, sp);
        const pre = sp < 0 ? '' : head.slice(sp + 1);
        rules[rules.length] = new CSSParserAtRule(name, parseValueListImpl(pre), null);
        i = end + 1;
        continue;
      }
      if (brace < 0) break;
      let depth = 1, j = brace + 1;
      while (j < s.length && depth > 0) {
        if (s[j] === '{') depth++;
        else if (s[j] === '}') depth--;
        j++;
      }
      const preludeText = s.slice(i, brace).trim();
      const bodyText = s.slice(brace + 1, j - 1);
      if (preludeText.startsWith('@')) {
        const sp = preludeText.slice(1).search(/\s/);
        const name = sp < 0 ? preludeText.slice(1) : preludeText.slice(1, 1 + sp);
        const pre = sp < 0 ? '' : preludeText.slice(2 + sp);
        rules[rules.length] = new CSSParserAtRule(name, parseValueListImpl(pre), parseRuleListImpl(bodyText));
      } else {
        rules[rules.length] = new CSSParserQualifiedRule(parseValueListImpl(preludeText), parseDeclListImpl(bodyText));
      }
      i = j;
    }
    return rules;
  };

  const readSource = (css) => {
    if (typeof css === 'string') return promiseResolve(css);
    if (css !== null && typeof css === 'object' && typeof css.getReader === 'function') {
      const reader = css.getReader();
      let text = '';
      const decoder = new TextDecoder();
      const pump = () => reader.read().then(({ done, value }) => {
        if (done) return text + decoder.decode();
        if (value) text += decoder.decode(value, { stream: true });
        return pump();
      });
      return pump();
    }
    return promiseResolve(Str(css));
  };

  const methods = {
    parseStylesheet(css, options = {}) {
      if (arguments.length < 1) return promiseReject(new TE("Failed to execute 'parseStylesheet' on 'CSS': 1 argument required, but only 0 present."));
      return readSource(css).then((text) => parseRuleListImpl(text));
    },
    parseRuleList(css, options = {}) {
      if (arguments.length < 1) return promiseReject(new TE("Failed to execute 'parseRuleList' on 'CSS': 1 argument required, but only 0 present."));
      return readSource(css).then((text) => parseRuleListImpl(text));
    },
    parseRule(css, options = {}) {
      if (arguments.length < 1) return promiseReject(new TE("Failed to execute 'parseRule' on 'CSS': 1 argument required, but only 0 present."));
      return readSource(css).then((text) => parseRuleListImpl(text)[0] ?? null);
    },
    parseDeclarationList(css, options = {}) {
      if (arguments.length < 1) return promiseReject(new TE("Failed to execute 'parseDeclarationList' on 'CSS': 1 argument required, but only 0 present."));
      return readSource(css).then((text) => parseDeclListImpl(text));
    },
    parseDeclaration(css, options = {}) {
      if (arguments.length < 1) throw new TE("Failed to execute 'parseDeclaration' on 'CSS': 1 argument required, but only 0 present.");
      return parseDeclarationImpl(css);
    },
    parseValue(css) {
      if (arguments.length < 1) throw new TE("Failed to execute 'parseValue' on 'CSS': 1 argument required, but only 0 present.");
      return parseValueListImpl(css)[0] ?? '';
    },
    parseValueList(css) {
      if (arguments.length < 1) throw new TE("Failed to execute 'parseValueList' on 'CSS': 1 argument required, but only 0 present.");
      return parseValueListImpl(css);
    },
    parseCommaValueList(css) {
      if (arguments.length < 1) throw new TE("Failed to execute 'parseCommaValueList' on 'CSS': 1 argument required, but only 0 present.");
      return splitCommaValues(parseValueListImpl(css));
    },
  };

  const classes = {
    CSSParserRule,
    CSSParserAtRule,
    CSSParserQualifiedRule,
    CSSParserDeclaration,
    CSSParserValue,
    CSSParserBlock,
    CSSParserFunction,
  };
  for (const name of getOwnPropertyNames(classes)) {
    const cls = classes[name];
    for (const prop of getOwnPropertyNames(cls.prototype)) {
      if (prop === 'constructor') continue;
      const desc = getOwnPropertyDescriptor(cls.prototype, prop);
      if (!desc) continue;
      desc.enumerable = true;
      defineProperty(cls.prototype, prop, desc);
    }
    defineProperty(cls.prototype, symbolToStringTag, { value: name, configurable: true });
  }

  return freeze({
    CSSParserRule,
    CSSParserAtRule,
    CSSParserQualifiedRule,
    CSSParserDeclaration,
    CSSParserValue,
    CSSParserBlock,
    CSSParserFunction,
    addMethods(css) {
      for (const name of getOwnPropertyNames(methods)) {
        defineProperty(css, name, {
          value: methods[name],
          writable: true,
          enumerable: true,
          configurable: true,
        });
      }
    },
  });
});
