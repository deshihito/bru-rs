'use strict';
/* bru-rs JS runtime prelude.
 * Implements the bruno-js script surface (bru / req / res / test / expect /
 * assert / require) on plain QuickJS. State lives in globalThis.__state and
 * is exchanged with the Rust host as JSON (see __bru_init / __bru_extract).
 */

// ---------------------------------------------------------------- utilities
function __utf8Encode(str) {
  const bytes = [];
  const s = String(str);
  for (let i = 0; i < s.length; i++) {
    let cp = s.charCodeAt(i);
    if (cp >= 0xd800 && cp <= 0xdbff && i + 1 < s.length) {
      const lo = s.charCodeAt(i + 1);
      if (lo >= 0xdc00 && lo <= 0xdfff) {
        cp = 0x10000 + ((cp - 0xd800) << 10) + (lo - 0xdc00);
        i++;
      }
    }
    if (cp < 0x80) bytes.push(cp);
    else if (cp < 0x800) bytes.push(0xc0 | (cp >> 6), 0x80 | (cp & 0x3f));
    else if (cp < 0x10000) bytes.push(0xe0 | (cp >> 12), 0x80 | ((cp >> 6) & 0x3f), 0x80 | (cp & 0x3f));
    else bytes.push(0xf0 | (cp >> 18), 0x80 | ((cp >> 12) & 0x3f), 0x80 | ((cp >> 6) & 0x3f), 0x80 | (cp & 0x3f));
  }
  return bytes;
}
function __utf8Decode(bytes) {
  let out = '';
  let i = 0;
  while (i < bytes.length) {
    const b = bytes[i];
    let cp;
    if (b < 0x80) { cp = b; i += 1; }
    else if (b < 0xe0) { cp = ((b & 0x1f) << 6) | (bytes[i + 1] & 0x3f); i += 2; }
    else if (b < 0xf0) { cp = ((b & 0x0f) << 12) | ((bytes[i + 1] & 0x3f) << 6) | (bytes[i + 2] & 0x3f); i += 3; }
    else { cp = ((b & 0x07) << 18) | ((bytes[i + 1] & 0x3f) << 12) | ((bytes[i + 2] & 0x3f) << 6) | (bytes[i + 3] & 0x3f); i += 4; }
    if (cp > 0xffff) {
      cp -= 0x10000;
      out += String.fromCharCode(0xd800 + (cp >> 10), 0xdc00 + (cp & 0x3ff));
    } else out += String.fromCharCode(cp);
  }
  return out;
}
const __B64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
function __b64EncodeBytes(bytes) {
  let out = '';
  for (let i = 0; i < bytes.length; i += 3) {
    const a = bytes[i], b = i + 1 < bytes.length ? bytes[i + 1] : 0, c = i + 2 < bytes.length ? bytes[i + 2] : 0;
    out += __B64[a >> 2] + __B64[((a & 3) << 4) | (b >> 4)];
    out += i + 1 < bytes.length ? __B64[((b & 15) << 2) | (c >> 6)] : '=';
    out += i + 2 < bytes.length ? __B64[c & 63] : '=';
  }
  return out;
}
function __b64DecodeBytes(str) {
  const clean = String(str).replace(/[^A-Za-z0-9+/=]/g, '');
  const bytes = [];
  for (let i = 0; i < clean.length; i += 4) {
    const a = __B64.indexOf(clean[i]), b = __B64.indexOf(clean[i + 1]);
    const c = clean[i + 2] === '=' ? -1 : __B64.indexOf(clean[i + 2]);
    const d = clean[i + 3] === '=' ? -1 : __B64.indexOf(clean[i + 3]);
    bytes.push((a << 2) | (b >> 4));
    if (c >= 0) bytes.push(((b & 15) << 4) | (c >> 2));
    if (d >= 0) bytes.push(((c & 3) << 6) | d);
  }
  return bytes;
}
function __hexEncodeBytes(bytes) {
  return bytes.map((b) => b.toString(16).padStart(2, '0')).join('');
}
function __hexDecodeBytes(str) {
  const bytes = [];
  for (let i = 0; i + 1 < str.length; i += 2) bytes.push(parseInt(str.substr(i, 2), 16));
  return bytes;
}
globalThis.btoa = function (str) {
  const s = String(str);
  const bytes = [];
  for (let i = 0; i < s.length; i++) {
    const c = s.charCodeAt(i);
    if (c > 0xff) throw new Error("Failed to execute 'btoa': The string to be encoded contains characters outside of the Latin1 range.");
    bytes.push(c);
  }
  return __b64EncodeBytes(bytes);
};
globalThis.atob = function (str) {
  return __b64DecodeBytes(str).map((b) => String.fromCharCode(b)).join('');
};

// chai-style value formatting for assertion messages
function __fmt(v, depth) {
  depth = depth || 0;
  if (v === undefined) return 'undefined';
  if (v === null) return 'null';
  if (typeof v === 'string') return "'" + v + "'";
  if (typeof v === 'number' || typeof v === 'boolean' || typeof v === 'bigint') return String(v);
  if (typeof v === 'function') return '[Function' + (v.name ? ': ' + v.name : '') + ']';
  if (v instanceof RegExp) return String(v);
  if (v instanceof Date) return v.toISOString();
  if (v instanceof Error) return v.name + ': ' + v.message;
  if (depth > 3) return Array.isArray(v) ? '[ ... ]' : '{ ... }';
  if (Array.isArray(v)) return '[ ' + v.map((x) => __fmt(x, depth + 1)).join(', ') + ' ]';
  if (typeof v === 'object') {
    const keys = Object.keys(v);
    if (!keys.length) return '{}';
    return '{ ' + keys.map((k) => k + ': ' + __fmt(v[k], depth + 1)).join(', ') + ' }';
  }
  return String(v);
}
function __deepEqual(a, b) {
  if (a === b) return true;
  if (typeof a === 'number' && typeof b === 'number' && isNaN(a) && isNaN(b)) return true;
  if (a === null || b === null || typeof a !== 'object' || typeof b !== 'object') return false;
  if (a instanceof Date || b instanceof Date) return a instanceof Date && b instanceof Date && a.getTime() === b.getTime();
  if (a instanceof RegExp || b instanceof RegExp) return String(a) === String(b);
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  const ka = Object.keys(a), kb = Object.keys(b);
  if (ka.length !== kb.length) return false;
  for (const k of ka) {
    if (!Object.prototype.hasOwnProperty.call(b, k)) return false;
    if (!__deepEqual(a[k], b[k])) return false;
  }
  return true;
}
function __cloneDeep(v, seen) {
  if (v === null || typeof v !== 'object') return v;
  seen = seen || new Map();
  if (seen.has(v)) return seen.get(v);
  if (v instanceof Date) return new Date(v.getTime());
  if (v instanceof RegExp) return new RegExp(v.source, v.flags);
  const out = Array.isArray(v) ? [] : {};
  seen.set(v, out);
  for (const k of Object.keys(v)) out[k] = __cloneDeep(v[k], seen);
  return out;
}
function __formatArg(a) {
  if (typeof a === 'string') return a;
  if (a === undefined) return 'undefined';
  if (a === null) return 'null';
  if (typeof a === 'number' || typeof a === 'boolean') return String(a);
  if (a instanceof Error) return a.stack ? String(a.stack) : a.name + ': ' + a.message;
  try {
    const s = JSON.stringify(a);
    return s === undefined ? __fmt(a) : s;
  } catch (e) {
    return __fmt(a);
  }
}

// ------------------------------------------------------------------- Buffer
class Buffer extends Uint8Array {
  static from(input, encoding) {
    if (typeof input === 'string') {
      let bytes;
      if (encoding === 'base64') bytes = __b64DecodeBytes(input);
      else if (encoding === 'hex') bytes = __hexDecodeBytes(input);
      else if (encoding === 'latin1' || encoding === 'binary') bytes = Array.from(input, (c) => c.charCodeAt(0) & 0xff);
      else bytes = __utf8Encode(input);
      return new Buffer(bytes);
    }
    if (input instanceof ArrayBuffer) return new Buffer(new Uint8Array(input));
    if (ArrayBuffer.isView(input)) return new Buffer(Array.from(new Uint8Array(input.buffer, input.byteOffset, input.byteLength)));
    if (Array.isArray(input)) return new Buffer(input);
    throw new TypeError('Buffer.from: unsupported input type');
  }
  static alloc(size, fill) {
    const b = new Buffer(size);
    if (fill !== undefined) b.fill(typeof fill === 'string' ? fill.charCodeAt(0) : fill);
    return b;
  }
  static allocUnsafe(size) { return new Buffer(size); }
  static isBuffer(x) { return x instanceof Buffer; }
  static byteLength(input, encoding) {
    if (typeof input === 'string') return Buffer.from(input, encoding).length;
    if (ArrayBuffer.isView(input)) return input.byteLength;
    if (input instanceof ArrayBuffer) return input.byteLength;
    return 0;
  }
  static concat(list, totalLength) {
    const len = totalLength !== undefined ? totalLength : list.reduce((n, b) => n + b.length, 0);
    const out = new Buffer(len);
    let off = 0;
    for (const b of list) { out.set(b, off); off += b.length; }
    return out;
  }
  toString(encoding, start, end) {
    const bytes = Array.from(this.subarray(start || 0, end === undefined ? this.length : end));
    if (encoding === 'base64') return __b64EncodeBytes(bytes);
    if (encoding === 'hex') return __hexEncodeBytes(bytes);
    if (encoding === 'latin1' || encoding === 'binary') return bytes.map((b) => String.fromCharCode(b)).join('');
    return __utf8Decode(bytes);
  }
  toJSON() { return { type: 'Buffer', data: Array.from(this) }; }
}
globalThis.Buffer = Buffer;

// ------------------------------------------------------- chai-like expect
class AssertionError extends Error {
  constructor(message, actual, expected) {
    super(message);
    this.name = 'AssertionError';
    this.actual = actual;
    this.expected = expected;
  }
}
globalThis.__AssertionError = AssertionError;

class Assertion {
  constructor(obj, msg) {
    this._obj = obj;
    this._msg = msg || '';
    this.__negate = false;
    this.__deep = false;
  }
  _assert(expr, posMsg, negMsg, actual, expected) {
    const msg = this.__negate ? negMsg : posMsg;
    const failed = this.__negate ? !!expr : !expr;
    if (failed) {
      throw new AssertionError((this._msg ? this._msg + ': ' : '') + msg, actual, expected);
    }
    return this;
  }
  _fmtThis() { return __fmt(this._obj); }
  equal(expected) {
    const pass = this.__deep ? __deepEqual(this._obj, expected) : this._obj === expected;
    return this._assert(pass,
      'expected ' + this._fmtThis() + ' to ' + (this.__deep ? 'deep ' : '') + 'equal ' + __fmt(expected),
      'expected ' + this._fmtThis() + ' to not ' + (this.__deep ? 'deep ' : '') + 'equal ' + __fmt(expected),
      this._obj, expected);
  }
  eql(expected) {
    return this._assert(__deepEqual(this._obj, expected),
      'expected ' + this._fmtThis() + ' to deeply equal ' + __fmt(expected),
      'expected ' + this._fmtThis() + ' to not deeply equal ' + __fmt(expected),
      this._obj, expected);
  }
  include(val) {
    let pass = false;
    const o = this._obj;
    if (typeof o === 'string') pass = o.includes(val);
    else if (Array.isArray(o)) pass = o.some((x) => (this.__deep ? __deepEqual(x, val) : x === val));
    else if (o && typeof o === 'object' && val && typeof val === 'object') {
      pass = Object.keys(val).every((k) => __deepEqual(o[k], val[k]));
    }
    return this._assert(pass,
      'expected ' + this._fmtThis() + ' to include ' + __fmt(val),
      'expected ' + this._fmtThis() + ' to not include ' + __fmt(val), o, val);
  }
  contain(val) { return this.include(val); }
  contains(val) { return this.include(val); }
  includes(val) { return this.include(val); }
  property(name, val) {
    const o = this._obj;
    const has = o !== null && o !== undefined && name in Object(o);
    if (arguments.length < 2) {
      return this._assert(has,
        'expected ' + this._fmtThis() + " to have property '" + name + "'",
        'expected ' + this._fmtThis() + " to not have property '" + name + "'", o, name);
    }
    const actual = has ? o[name] : undefined;
    const pass = has && (this.__deep ? __deepEqual(actual, val) : actual === val);
    return this._assert(pass,
      'expected ' + this._fmtThis() + " to have property '" + name + "' of " + __fmt(val) + ', but got ' + __fmt(actual),
      'expected ' + this._fmtThis() + " to not have property '" + name + "' of " + __fmt(val), actual, val);
  }
  lengthOf(n) {
    const len = this._obj != null ? this._obj.length : undefined;
    return this._assert(len === n,
      'expected ' + this._fmtThis() + ' to have a length of ' + n + ' but got ' + len,
      'expected ' + this._fmtThis() + ' to not have a length of ' + n, len, n);
  }
  length(n) { return this.lengthOf(n); }
  above(n) {
    return this._assert(this._obj > n,
      'expected ' + this._fmtThis() + ' to be above ' + __fmt(n),
      'expected ' + this._fmtThis() + ' to be at most ' + __fmt(n), this._obj, n);
  }
  below(n) {
    return this._assert(this._obj < n,
      'expected ' + this._fmtThis() + ' to be below ' + __fmt(n),
      'expected ' + this._fmtThis() + ' to be at least ' + __fmt(n), this._obj, n);
  }
  least(n) {
    return this._assert(this._obj >= n,
      'expected ' + this._fmtThis() + ' to be at least ' + __fmt(n),
      'expected ' + this._fmtThis() + ' to be below ' + __fmt(n), this._obj, n);
  }
  most(n) {
    return this._assert(this._obj <= n,
      'expected ' + this._fmtThis() + ' to be at most ' + __fmt(n),
      'expected ' + this._fmtThis() + ' to be above ' + __fmt(n), this._obj, n);
  }
  within(lo, hi) {
    return this._assert(this._obj >= lo && this._obj <= hi,
      'expected ' + this._fmtThis() + ' to be within ' + lo + '..' + hi,
      'expected ' + this._fmtThis() + ' to not be within ' + lo + '..' + hi, this._obj, [lo, hi]);
  }
  closeTo(expected, delta) {
    return this._assert(Math.abs(this._obj - expected) <= delta,
      'expected ' + this._fmtThis() + ' to be close to ' + expected + ' +/- ' + delta,
      'expected ' + this._fmtThis() + ' to not be close to ' + expected + ' +/- ' + delta, this._obj, expected);
  }
  match(re) {
    const pass = typeof this._obj === 'string' && re.test(this._obj);
    return this._assert(pass,
      'expected ' + this._fmtThis() + ' to match ' + String(re),
      'expected ' + this._fmtThis() + ' to not match ' + String(re), this._obj, re);
  }
  string(substr) {
    const pass = typeof this._obj === 'string' && this._obj.includes(substr);
    return this._assert(pass,
      'expected ' + this._fmtThis() + ' to contain ' + __fmt(substr),
      'expected ' + this._fmtThis() + ' to not contain ' + __fmt(substr), this._obj, substr);
  }
  throw(msgOrType) {
    const fn = this._obj;
    if (typeof fn !== 'function') throw new AssertionError('expected ' + this._fmtThis() + ' to be a function');
    let thrown = null;
    try { fn(); } catch (e) { thrown = e; }
    let pass = thrown !== null;
    let detail = '';
    if (pass && msgOrType !== undefined) {
      if (typeof msgOrType === 'string') { pass = String(thrown && thrown.message).includes(msgOrType); detail = " error including '" + msgOrType + "'"; }
      else if (msgOrType instanceof RegExp) { pass = msgOrType.test(String(thrown && thrown.message)); detail = ' error matching ' + String(msgOrType); }
      else if (typeof msgOrType === 'function') { pass = thrown instanceof msgOrType; detail = ' error of type ' + (msgOrType.name || ''); }
    }
    return this._assert(pass,
      'expected [Function] to throw' + detail + (thrown ? '' : ' but nothing was thrown'),
      'expected [Function] to not throw' + detail + (thrown ? ' but ' + __fmt(thrown.message || thrown) + ' was thrown' : ''),
      thrown, msgOrType);
  }
  throws(m, t) { return this.throw(m, t); }
  Throw(m, t) { return this.throw(m, t); }
  keys() {
    const expectedKeys = Array.prototype.slice.call(arguments).flatMap((a) => (Array.isArray(a) ? a : [a])).map(String);
    const actualKeys = this._obj && typeof this._obj === 'object' ? Object.keys(this._obj) : [];
    const pass = expectedKeys.every((k) => actualKeys.includes(k)) && (this.__containsMode || actualKeys.length === expectedKeys.length);
    return this._assert(pass,
      'expected ' + this._fmtThis() + ' to have keys ' + __fmt(expectedKeys),
      'expected ' + this._fmtThis() + ' to not have keys ' + __fmt(expectedKeys), actualKeys, expectedKeys);
  }
  key(k) { return this.keys(k); }
  instanceOf(cls) {
    return this._assert(this._obj instanceof cls,
      'expected ' + this._fmtThis() + ' to be an instance of ' + (cls && cls.name),
      'expected ' + this._fmtThis() + ' to not be an instance of ' + (cls && cls.name), this._obj, cls);
  }
  instanceof(cls) { return this.instanceOf(cls); }
  oneOf(list) {
    const pass = Array.isArray(list) && list.some((x) => x === this._obj || __deepEqual(x, this._obj));
    return this._assert(pass,
      'expected ' + this._fmtThis() + ' to be one of ' + __fmt(list),
      'expected ' + this._fmtThis() + ' to not be one of ' + __fmt(list), this._obj, list);
  }
  satisfy(fn) {
    return this._assert(!!fn(this._obj),
      'expected ' + this._fmtThis() + ' to satisfy the given function',
      'expected ' + this._fmtThis() + ' to not satisfy the given function', this._obj);
  }
  jsonSchema() {
    throw new Error('expect(...).to.have.jsonSchema is not supported by the bru-rs JS runtime (ajv is not bundled)');
  }
}
// chain words
['to', 'be', 'been', 'is', 'and', 'has', 'have', 'with', 'that', 'which', 'at', 'of', 'same', 'but', 'does', 'still', 'also'].forEach((w) => {
  Object.defineProperty(Assertion.prototype, w, { get: function () { return this; }, configurable: true });
});
Object.defineProperty(Assertion.prototype, 'not', {
  get: function () { const a = Object.create(Object.getPrototypeOf(this)); Object.assign(a, this); a.__negate = !this.__negate; return a; },
  configurable: true
});
Object.defineProperty(Assertion.prototype, 'deep', {
  get: function () { const a = Object.create(Object.getPrototypeOf(this)); Object.assign(a, this); a.__deep = true; return a; },
  configurable: true
});
Object.defineProperty(Assertion.prototype, 'any', {
  get: function () { this.__containsMode = true; return this; }, configurable: true
});
function __propAssert(name, check, posWord, negWord) {
  Object.defineProperty(Assertion.prototype, name, {
    get: function () {
      return this._assert(check(this._obj),
        'expected ' + this._fmtThis() + ' to be ' + posWord,
        'expected ' + this._fmtThis() + ' to ' + (negWord || ('not be ' + posWord)), this._obj);
    },
    configurable: true
  });
}
__propAssert('true', (v) => v === true, 'true');
__propAssert('false', (v) => v === false, 'false');
__propAssert('null', (v) => v === null, 'null');
__propAssert('undefined', (v) => v === undefined, 'undefined');
__propAssert('ok', (v) => !!v, 'truthy', 'be falsy');
__propAssert('exist', (v) => v !== null && v !== undefined, 'existing', 'not exist');
__propAssert('exists', (v) => v !== null && v !== undefined, 'existing', 'not exist');
__propAssert('empty', (v) => v != null && (v.length === 0 || Object.keys(v).length === 0), 'empty');
__propAssert('json', (v) => typeof v === 'object' && v !== null && (Array.isArray(v) || Object.prototype.toString.call(v) === '[object Object]'), 'JSON');

function expect(obj, msg) { return new Assertion(obj, msg); }
globalThis.expect = expect;

// chai.assert subset
function __assertFail(msg, actual, expected) { throw new AssertionError(msg, actual, expected); }
const assert = {
  equal: (a, e, m) => { if (a != e) __assertFail((m ? m + ': ' : '') + 'expected ' + __fmt(a) + ' to equal ' + __fmt(e), a, e); },
  strictEqual: (a, e, m) => { if (a !== e) __assertFail((m ? m + ': ' : '') + 'expected ' + __fmt(a) + ' to equal ' + __fmt(e), a, e); },
  notEqual: (a, e, m) => { if (a == e) __assertFail((m ? m + ': ' : '') + 'expected ' + __fmt(a) + ' to not equal ' + __fmt(e), a, e); },
  deepEqual: (a, e, m) => { if (!__deepEqual(a, e)) __assertFail((m ? m + ': ' : '') + 'expected ' + __fmt(a) + ' to deeply equal ' + __fmt(e), a, e); },
  notDeepEqual: (a, e, m) => { if (__deepEqual(a, e)) __assertFail((m ? m + ': ' : '') + 'expected ' + __fmt(a) + ' to not deeply equal ' + __fmt(e), a, e); },
  isTrue: (v, m) => { if (v !== true) __assertFail((m ? m + ': ' : '') + 'expected ' + __fmt(v) + ' to be true', v, true); },
  isFalse: (v, m) => { if (v !== false) __assertFail((m ? m + ': ' : '') + 'expected ' + __fmt(v) + ' to be false', v, false); },
  isNull: (v, m) => { if (v !== null) __assertFail((m ? m + ': ' : '') + 'expected ' + __fmt(v) + ' to be null', v, null); },
  isNotNull: (v, m) => { if (v === null) __assertFail((m ? m + ': ' : '') + 'expected ' + __fmt(v) + ' to not be null', v); },
  isUndefined: (v, m) => { if (v !== undefined) __assertFail((m ? m + ': ' : '') + 'expected ' + __fmt(v) + ' to be undefined', v); },
  isDefined: (v, m) => { if (v === undefined) __assertFail((m ? m + ': ' : '') + 'expected ' + __fmt(v) + ' to not be undefined', v); },
  exists: (v, m) => { if (v === null || v === undefined) __assertFail((m ? m + ': ' : '') + 'expected ' + __fmt(v) + ' to exist', v); },
  isOk: (v, m) => { if (!v) __assertFail((m ? m + ': ' : '') + 'expected ' + __fmt(v) + ' to be truthy', v); },
  isNotOk: (v, m) => { if (v) __assertFail((m ? m + ': ' : '') + 'expected ' + __fmt(v) + ' to be falsy', v); },
  include: (hay, needle, m) => { const a = new Assertion(hay, m); a.__negate = false; a.include(needle); },
  notInclude: (hay, needle, m) => { const a = new Assertion(hay, m); a.__negate = true; a.include(needle); },
  lengthOf: (v, n, m) => { new Assertion(v, m).lengthOf(n); },
  isAbove: (v, n, m) => { new Assertion(v, m).above(n); },
  isBelow: (v, n, m) => { new Assertion(v, m).below(n); },
  isAtLeast: (v, n, m) => { new Assertion(v, m).least(n); },
  isAtMost: (v, n, m) => { new Assertion(v, m).most(n); },
  property: (o, name, val, m) => { const a = new Assertion(o, m); if (val === undefined && arguments.length < 3) a.property(name); else a.property(name, val); },
  notProperty: (o, name, m) => { const a = new Assertion(o, m); a.__negate = true; a.property(name); },
  match: (v, re, m) => { new Assertion(v, m).match(re); },
  throws: (fn, msgOrType, m) => { new Assertion(fn, m).throw(msgOrType); },
  throw: (fn, msgOrType, m) => { new Assertion(fn, m).throw(msgOrType); },
  doesNotThrow: (fn, m) => { const a = new Assertion(fn, m); a.__negate = true; a.throw(); },
  isString: (v, m) => { if (typeof v !== 'string') __assertFail((m ? m + ': ' : '') + 'expected ' + __fmt(v) + ' to be a string', v); },
  isNumber: (v, m) => { if (typeof v !== 'number') __assertFail((m ? m + ': ' : '') + 'expected ' + __fmt(v) + ' to be a number', v); },
  isBoolean: (v, m) => { if (typeof v !== 'boolean') __assertFail((m ? m + ': ' : '') + 'expected ' + __fmt(v) + ' to be a boolean', v); },
  isArray: (v, m) => { if (!Array.isArray(v)) __assertFail((m ? m + ': ' : '') + 'expected ' + __fmt(v) + ' to be an array', v); },
  isObject: (v, m) => { if (typeof v !== 'object' || v === null) __assertFail((m ? m + ': ' : '') + 'expected ' + __fmt(v) + ' to be an object', v); },
  isFunction: (v, m) => { if (typeof v !== 'function') __assertFail((m ? m + ': ' : '') + 'expected ' + __fmt(v) + ' to be a function', v); },
  typeOf: (v, t, m) => { const actual = Array.isArray(v) ? 'array' : v === null ? 'null' : typeof v; if (actual !== t) __assertFail((m ? m + ': ' : '') + 'expected ' + __fmt(v) + ' to be a ' + t, actual, t); },
  instanceOf: (v, cls, m) => { new Assertion(v, m).instanceOf(cls); },
  closeTo: (v, e, d, m) => { new Assertion(v, m).closeTo(e, d); },
  oneOf: (v, list, m) => { new Assertion(v, m).oneOf(list); },
  isEmpty: (v, m) => { if (!(v != null && (v.length === 0 || Object.keys(Object(v)).length === 0))) __assertFail((m ? m + ': ' : '') + 'expected ' + __fmt(v) + ' to be empty', v); },
  fail: (m) => { __assertFail(m || 'assert.fail()'); }
};
globalThis.assert = assert;

// ------------------------------------------------------------- bruno-query
// Port of @usebruno/query get(): dot paths, `..` deep search, [n] indexing
// and [?] filter/map with a predicate function or object.
function __bqNormalize(value) {
  if (!Array.isArray(value)) return value;
  const values = [];
  value.forEach((item) => {
    const v = __bqNormalize(item);
    if (v != null) values.push(...(Array.isArray(v) ? v : [v]));
  });
  return values.length ? values : undefined;
}
function __bqGetValue(source, prop, deep) {
  if (typeof source !== 'object' || source === null) return undefined;
  let value;
  if (Array.isArray(source)) {
    value = source.map((item) => __bqGetValue(item, prop, deep));
  } else {
    value = source[prop];
    if (deep) {
      value = [value];
      for (const key of Object.keys(source)) {
        if (key !== prop && typeof source[key] === 'object' && source[key] !== null) {
          value.push(__bqGetValue(source[key], prop, deep));
        }
      }
    }
  }
  return __bqNormalize(value);
}
function __bqFilterOrMap(source, funOrObj) {
  const fun = typeof funOrObj === 'object' && funOrObj !== null
    ? (item) => Object.entries(funOrObj).every(([k, v]) => item[k] === v)
    : funOrObj;
  const isArray = Array.isArray(source);
  const list = isArray ? source : [source];
  const result = [];
  for (const item of list) {
    if (item == null) continue;
    const value = fun(item);
    if (value === true) result.push(item);
    else if (value != null && value !== false) result.push(value);
  }
  return __bqNormalize(isArray ? result : result[0]);
}
function __bqGet(source, path) {
  const fns = Array.prototype.slice.call(arguments, 2);
  const paths = String(path)
    .replace(/\s+/g, '')
    .split(/(\.{1,2}|\[\?\]|\[\d+\])/g)
    .filter((s) => s.length > 0)
    .map((str) => {
      str = str.replace(/\[|\]/g, '');
      const index = parseInt(str, 10);
      return isNaN(index) ? str : index;
    });
  let index = 0, lookbehind = '', funIndex = 0;
  while (source != null && index < paths.length) {
    const token = paths[index++];
    if (token === '..' || token === '.') { /* separator */ }
    else if (token === '?') {
      const fun = fns[funIndex++];
      if (fun == null) throw new Error('missing function for ' + lookbehind);
      source = __bqFilterOrMap(source, fun);
    } else if (typeof token === 'number') {
      source = __bqNormalize(source[token]);
    } else {
      source = __bqGetValue(source, token, lookbehind === '..');
    }
    lookbehind = token;
  }
  return source;
}

// ------------------------------------------------------------------ lodash
const _ = {
  get: (obj, path, def) => {
    if (obj == null) return def;
    const keys = Array.isArray(path) ? path : String(path).replace(/\[(\d+)\]/g, '.$1').split('.').filter((s) => s.length);
    let cur = obj;
    for (const k of keys) { if (cur == null) return def; cur = cur[k]; }
    return cur === undefined ? def : cur;
  },
  set: (obj, path, value) => {
    const keys = Array.isArray(path) ? path : String(path).replace(/\[(\d+)\]/g, '.$1').split('.').filter((s) => s.length);
    let cur = obj;
    keys.forEach((k, i) => {
      if (i === keys.length - 1) cur[k] = value;
      else { if (cur[k] == null || typeof cur[k] !== 'object') cur[k] = /^\d+$/.test(keys[i + 1]) ? [] : {}; cur = cur[k]; }
    });
    return obj;
  },
  has: (obj, path) => _.get(obj, path) !== undefined || (obj != null && (Array.isArray(path) ? path : String(path).split('.')).every((k) => { const ok = obj != null && k in Object(obj); obj = obj && obj[k]; return ok; })),
  unset: (obj, path) => { const keys = String(path).split('.'); const last = keys.pop(); let cur = obj; for (const k of keys) { if (cur == null) return false; cur = cur[k]; } return cur != null ? delete cur[last] : false; },
  cloneDeep: (v) => __cloneDeep(v),
  clone: (v) => (Array.isArray(v) ? v.slice() : v && typeof v === 'object' ? Object.assign({}, v) : v),
  isEqual: (a, b) => __deepEqual(a, b),
  merge: (target) => { const srcs = Array.prototype.slice.call(arguments, 1); for (const src of srcs) { if (!src) continue; for (const k of Object.keys(src)) { if (src[k] && typeof src[k] === 'object' && target[k] && typeof target[k] === 'object' && !Array.isArray(src[k])) _.merge(target[k], src[k]); else target[k] = __cloneDeep(src[k]); } } return target; },
  assign: (t) => Object.assign.apply(null, arguments),
  defaults: (t) => { for (let i = 1; i < arguments.length; i++) { const s = arguments[i]; if (!s) continue; for (const k of Object.keys(s)) if (t[k] === undefined) t[k] = s[k]; } return t; },
  pick: (obj, keys) => { const out = {}; (Array.isArray(keys) ? keys : [keys]).forEach((k) => { if (obj != null && k in Object(obj)) out[k] = obj[k]; }); return out; },
  omit: (obj, keys) => { const out = Object.assign({}, obj); (Array.isArray(keys) ? keys : [keys]).forEach((k) => delete out[k]); return out; },
  keys: (o) => Object.keys(o || {}),
  values: (o) => Object.values(o || {}),
  entries: (o) => Object.entries(o || {}),
  fromPairs: (pairs) => Object.fromEntries(pairs),
  map: (col, fn) => (Array.isArray(col) ? col : Object.values(col || {})).map(typeof fn === 'function' ? fn : (o) => _.get(o, fn)),
  filter: (col, pred) => { const arr = Array.isArray(col) ? col : Object.values(col || {}); if (typeof pred === 'function') return arr.filter(pred); if (pred && typeof pred === 'object') return arr.filter((o) => Object.entries(pred).every(([k, v]) => __deepEqual(o[k], v))); if (typeof pred === 'string') return arr.filter((o) => !!_.get(o, pred)); return arr.filter(Boolean); },
  find: (col, pred) => _.filter(col, pred)[0],
  forEach: (col, fn) => { (Array.isArray(col) ? col : Object.entries(col || {})).forEach(fn); return col; },
  reduce: (col, fn, acc) => (Array.isArray(col) ? col : Object.values(col || {})).reduce(fn, acc),
  includes: (col, v) => (typeof col === 'string' ? col.includes(v) : (col || []).includes(v)),
  uniq: (arr) => Array.from(new Set(arr)),
  uniqBy: (arr, fn) => { const seen = new Set(); return arr.filter((x) => { const k = typeof fn === 'function' ? fn(x) : _.get(x, fn); if (seen.has(k)) return false; seen.add(k); return true; }); },
  chunk: (arr, size) => { const out = []; for (let i = 0; i < arr.length; i += size) out.push(arr.slice(i, i + size)); return out; },
  flatten: (arr) => arr.flat(),
  flattenDeep: (arr) => arr.flat(Infinity),
  compact: (arr) => arr.filter(Boolean),
  concat: function () { return Array.prototype.concat.apply([], arguments); },
  groupBy: (arr, fn) => { const out = {}; arr.forEach((x) => { const k = typeof fn === 'function' ? fn(x) : _.get(x, fn); (out[k] = out[k] || []).push(x); }); return out; },
  keyBy: (arr, fn) => { const out = {}; arr.forEach((x) => { out[typeof fn === 'function' ? fn(x) : _.get(x, fn)] = x; }); return out; },
  sortBy: (arr, fns) => { const keys = Array.isArray(fns) ? fns : [fns]; return arr.slice().sort((a, b) => { for (const f of keys) { const va = typeof f === 'function' ? f(a) : _.get(a, f), vb = typeof f === 'function' ? f(b) : _.get(b, f); if (va < vb) return -1; if (va > vb) return 1; } return 0; }); },
  sum: (arr) => (arr || []).reduce((a, b) => a + (typeof b === 'number' ? b : 0), 0),
  mean: (arr) => (arr.length ? _.sum(arr) / arr.length : 0),
  min: (arr) => Math.min.apply(null, arr),
  max: (arr) => Math.max.apply(null, arr),
  range: (a, b, step) => { if (b === undefined) { b = a; a = 0; } step = step || 1; const out = []; for (let i = a; step > 0 ? i < b : i > b; i += step) out.push(i); return out; },
  isString: (v) => typeof v === 'string',
  isNumber: (v) => typeof v === 'number',
  isBoolean: (v) => typeof v === 'boolean',
  isArray: Array.isArray,
  isObject: (v) => v !== null && typeof v === 'object',
  isFunction: (v) => typeof v === 'function',
  isNil: (v) => v === null || v === undefined,
  isEmpty: (v) => v == null || v.length === 0 || (typeof v === 'object' && Object.keys(v).length === 0),
  isUndefined: (v) => v === undefined,
  isNull: (v) => v === null,
  camelCase: (s) => String(s).toLowerCase().replace(/[^a-zA-Z0-9]+(.)/g, (m, c) => c.toUpperCase()).replace(/^[A-Z]/, (c) => c.toLowerCase()),
  snakeCase: (s) => String(s).replace(/([a-z0-9])([A-Z])/g, '$1_$2').replace(/[^a-zA-Z0-9]+/g, '_').toLowerCase(),
  kebabCase: (s) => String(s).replace(/([a-z0-9])([A-Z])/g, '$1-$2').replace(/[^a-zA-Z0-9]+/g, '-').toLowerCase(),
  capitalize: (s) => String(s).charAt(0).toUpperCase() + String(s).slice(1).toLowerCase(),
  upperFirst: (s) => String(s).charAt(0).toUpperCase() + String(s).slice(1),
  lowerFirst: (s) => String(s).charAt(0).toLowerCase() + String(s).slice(1),
  trim: (s, chars) => (chars ? String(s).replace(new RegExp('^[' + chars + ']+|[' + chars + ']+$', 'g'), '') : String(s).trim()),
  startsWith: (s, t, p) => String(s).startsWith(t, p),
  endsWith: (s, t, p) => String(s).endsWith(t, p),
  repeat: (s, n) => String(s).repeat(n),
  padStart: (s, len, chars) => String(s).padStart(len, chars),
  padEnd: (s, len, chars) => String(s).padEnd(len, chars),
  debounce: (fn) => fn,
  throttle: (fn) => fn,
  once: (fn) => { let done = false, res; return function () { if (!done) { done = true; res = fn.apply(this, arguments); } return res; }; },
  random: (lo, hi) => { if (hi === undefined) { hi = lo; lo = 0; } return lo + Math.floor(Math.random() * (hi - lo + 1)); },
  sample: (arr) => arr[Math.floor(Math.random() * arr.length)],
  shuffle: (arr) => { const a = arr.slice(); for (let i = a.length - 1; i > 0; i--) { const j = Math.floor(Math.random() * (i + 1)); const t = a[i]; a[i] = a[j]; a[j] = t; } return a; },
  zipObject: (keys, vals) => { const out = {}; keys.forEach((k, i) => { out[k] = vals[i]; }); return out; },
  invert: (obj) => { const out = {}; for (const k of Object.keys(obj)) out[obj[k]] = k; return out; },
  getPrototypeOf: Object.getPrototypeOf
};
globalThis._ = _;

// ------------------------------------------------------------- crypto (JS)
function __sha256Bytes(inputBytes) {
  const K = [0x428a2f98,0x71374491,0xb5c0fbcf,0xe9b5dba5,0x3956c25b,0x59f111f1,0x923f82a4,0xab1c5ed5,0xd807aa98,0x12835b01,0x243185be,0x550c7dc3,0x72be5d74,0x80deb1fe,0x9bdc06a7,0xc19bf174,0xe49b69c1,0xefbe4786,0x0fc19dc6,0x240ca1cc,0x2de92c6f,0x4a7484aa,0x5cb0a9dc,0x76f988da,0x983e5152,0xa831c66d,0xb00327c8,0xbf597fc7,0xc6e00bf3,0xd5a79147,0x06ca6351,0x14292967,0x27b70a85,0x2e1b2138,0x4d2c6dfc,0x53380d13,0x650a7354,0x766a0abb,0x81c2c92e,0x92722c85,0xa2bfe8a1,0xa81a664b,0xc24b8b70,0xc76c51a3,0xd192e819,0xd6990624,0xf40e3585,0x106aa070,0x19a4c116,0x1e376c08,0x2748774c,0x34b0bcb5,0x391c0cb3,0x4ed8aa4a,0x5b9cca4f,0x682e6ff3,0x748f82ee,0x78a5636f,0x84c87814,0x8cc70208,0x90befffa,0xa4506ceb,0xbef9a3f7,0xc67178f2];
  let h0=0x6a09e667,h1=0xbb67ae85,h2=0x3c6ef372,h3=0xa54ff53a,h4=0x510e527f,h5=0x9b05688c,h6=0x1f83d9ab,h7=0x5be0cd19;
  const bytes = inputBytes.slice();
  const bitLenHi = Math.floor(inputBytes.length / 0x20000000), bitLenLo = (inputBytes.length << 3) >>> 0;
  bytes.push(0x80);
  while (bytes.length % 64 !== 56) bytes.push(0);
  bytes.push((bitLenHi >>> 24) & 0xff, (bitLenHi >>> 16) & 0xff, (bitLenHi >>> 8) & 0xff, bitLenHi & 0xff,
             (bitLenLo >>> 24) & 0xff, (bitLenLo >>> 16) & 0xff, (bitLenLo >>> 8) & 0xff, bitLenLo & 0xff);
  const rotr = (x, n) => ((x >>> n) | (x << (32 - n))) >>> 0;
  const w = new Array(64);
  for (let off = 0; off < bytes.length; off += 64) {
    for (let t = 0; t < 16; t++) w[t] = ((bytes[off + t * 4] << 24) | (bytes[off + t * 4 + 1] << 16) | (bytes[off + t * 4 + 2] << 8) | bytes[off + t * 4 + 3]) >>> 0;
    for (let t = 16; t < 64; t++) {
      const s0 = (rotr(w[t - 15], 7) ^ rotr(w[t - 15], 18) ^ (w[t - 15] >>> 3)) >>> 0;
      const s1 = (rotr(w[t - 2], 17) ^ rotr(w[t - 2], 19) ^ (w[t - 2] >>> 10)) >>> 0;
      w[t] = (w[t - 16] + s0 + w[t - 7] + s1) >>> 0;
    }
    let a=h0,b=h1,c=h2,d=h3,e=h4,f=h5,g=h6,h=h7;
    for (let t = 0; t < 64; t++) {
      const S1 = (rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25)) >>> 0;
      const ch = ((e & f) ^ (~e & g)) >>> 0;
      const temp1 = (h + S1 + ch + K[t] + w[t]) >>> 0;
      const S0 = (rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22)) >>> 0;
      const maj = ((a & b) ^ (a & c) ^ (b & c)) >>> 0;
      const temp2 = (S0 + maj) >>> 0;
      h=g; g=f; f=e; e=(d+temp1)>>>0; d=c; c=b; b=a; a=(temp1+temp2)>>>0;
    }
    h0=(h0+a)>>>0; h1=(h1+b)>>>0; h2=(h2+c)>>>0; h3=(h3+d)>>>0; h4=(h4+e)>>>0; h5=(h5+f)>>>0; h6=(h6+g)>>>0; h7=(h7+h)>>>0;
  }
  const out = [];
  [h0,h1,h2,h3,h4,h5,h6,h7].forEach((h) => out.push((h >>> 24) & 0xff, (h >>> 16) & 0xff, (h >>> 8) & 0xff, h & 0xff));
  return out;
}
function __md5Bytes(inputBytes) {
  const S = [7,12,17,22,7,12,17,22,7,12,17,22,7,12,17,22,5,9,14,20,5,9,14,20,5,9,14,20,5,9,14,20,4,11,16,23,4,11,16,23,4,11,16,23,4,11,16,23,6,10,15,21,6,10,15,21,6,10,15,21,6,10,15,21];
  const K = [];
  for (let i = 0; i < 64; i++) K[i] = Math.floor(Math.abs(Math.sin(i + 1)) * 4294967296) >>> 0;
  const bytes = inputBytes.slice();
  const bitLenLo = (inputBytes.length << 3) >>> 0, bitLenHi = Math.floor(inputBytes.length / 0x20000000) >>> 0;
  bytes.push(0x80);
  while (bytes.length % 64 !== 56) bytes.push(0);
  for (let i = 0; i < 4; i++) bytes.push((bitLenLo >>> (8 * i)) & 0xff);
  for (let i = 0; i < 4; i++) bytes.push((bitLenHi >>> (8 * i)) & 0xff);
  let a0=0x67452301, b0=0xefcdab89, c0=0x98badcfe, d0=0x10325476;
  const rotl = (x, n) => ((x << n) | (x >>> (32 - n))) >>> 0;
  for (let off = 0; off < bytes.length; off += 64) {
    const M = [];
    for (let t = 0; t < 16; t++) M[t] = (bytes[off + t * 4] | (bytes[off + t * 4 + 1] << 8) | (bytes[off + t * 4 + 2] << 16) | (bytes[off + t * 4 + 3] << 24)) >>> 0;
    let A=a0,B=b0,C=c0,D=d0;
    for (let i = 0; i < 64; i++) {
      let F, g;
      if (i < 16) { F = (B & C) | (~B & D); g = i; }
      else if (i < 32) { F = (D & B) | (~D & C); g = (5 * i + 1) % 16; }
      else if (i < 48) { F = B ^ C ^ D; g = (3 * i + 5) % 16; }
      else { F = C ^ (B | ~D); g = (7 * i) % 16; }
      F = (F + A + K[i] + M[g]) >>> 0;
      A=D; D=C; C=B; B = (B + rotl(F, S[i])) >>> 0;
    }
    a0=(a0+A)>>>0; b0=(b0+B)>>>0; c0=(c0+C)>>>0; d0=(d0+D)>>>0;
  }
  const out = [];
  [a0,b0,c0,d0].forEach((h) => out.push(h & 0xff, (h >>> 8) & 0xff, (h >>> 16) & 0xff, (h >>> 24) & 0xff));
  return out;
}
function __toBytes(data) {
  if (data && data.__wordArrayBytes) return data.__wordArrayBytes.slice();
  if (typeof data === 'string') return __utf8Encode(data);
  if (data instanceof Uint8Array) return Array.from(data);
  if (Array.isArray(data)) return data.slice();
  return __utf8Encode(String(data));
}
function __wordArray(bytes) {
  return {
    __wordArrayBytes: bytes,
    words: bytes,
    toString: function (enc) {
      if (enc === CryptoJS.enc.Hex || enc === undefined || enc === CryptoJS.enc) return __hexEncodeBytes(bytes);
      if (enc === CryptoJS.enc.Base64) return __b64EncodeBytes(bytes);
      if (enc === CryptoJS.enc.Utf8) return __utf8Decode(bytes);
      if (enc === CryptoJS.enc.Latin1) return bytes.map((b) => String.fromCharCode(b)).join('');
      return __hexEncodeBytes(bytes);
    }
  };
}
const CryptoJS = {
  enc: {
    Hex: { stringify: (wa) => __hexEncodeBytes(__toBytes(wa)), parse: (s) => __wordArray(__hexDecodeBytes(s)) },
    Base64: { stringify: (wa) => __b64EncodeBytes(__toBytes(wa)), parse: (s) => __wordArray(__b64DecodeBytes(s)) },
    Utf8: { stringify: (wa) => __utf8Decode(__toBytes(wa)), parse: (s) => __wordArray(__utf8Encode(s)) },
    Latin1: { stringify: (wa) => __toBytes(wa).map((b) => String.fromCharCode(b)).join(''), parse: (s) => __wordArray(Array.from(String(s), (c) => c.charCodeAt(0) & 0xff)) }
  },
  lib: { WordArray: { create: (bytes) => __wordArray(Array.isArray(bytes) ? bytes : __toBytes(bytes)) } },
  MD5: (data) => __wordArray(__md5Bytes(__toBytes(data))),
  SHA256: (data) => __wordArray(__sha256Bytes(__toBytes(data))),
  SHA512: () => { throw new Error('CryptoJS.SHA512 is not supported by the bru-rs JS runtime'); },
  HmacSHA256: (data, key) => {
    let keyBytes = __toBytes(key);
    if (keyBytes.length > 64) keyBytes = __sha256Bytes(keyBytes);
    while (keyBytes.length < 64) keyBytes.push(0);
    const ipad = keyBytes.map((b) => b ^ 0x36), opad = keyBytes.map((b) => b ^ 0x5c);
    return __wordArray(__sha256Bytes(opad.concat(__sha256Bytes(ipad.concat(__toBytes(data))))));
  },
  HmacMD5: () => { throw new Error('CryptoJS.HmacMD5 is not supported by the bru-rs JS runtime'); },
  AES: {
    encrypt: () => { throw new Error('CryptoJS.AES is not supported by the bru-rs JS runtime'); },
    decrypt: () => { throw new Error('CryptoJS.AES is not supported by the bru-rs JS runtime'); }
  },
  PBKDF2: () => { throw new Error('CryptoJS.PBKDF2 is not supported by the bru-rs JS runtime'); }
};
globalThis.CryptoJS = CryptoJS;

// ------------------------------------------------------------------ moment
function __moment(input) {
  const d = input === undefined ? new Date() : input instanceof Date ? input : new Date(input);
  const pad = (n, l) => String(n).padStart(l || 2, '0');
  const api = {
    _date: d,
    isValid: () => !isNaN(d.getTime()),
    toDate: () => d,
    valueOf: () => d.getTime(),
    unix: () => Math.floor(d.getTime() / 1000),
    toISOString: () => d.toISOString(),
    toJSON: () => d.toISOString(),
    format: (fmtStr) => {
      if (!fmtStr) return d.toISOString();
      const tokens = {
        YYYY: String(d.getFullYear()), YY: String(d.getFullYear()).slice(2),
        MM: pad(d.getMonth() + 1), M: String(d.getMonth() + 1),
        DD: pad(d.getDate()), D: String(d.getDate()),
        HH: pad(d.getHours()), H: String(d.getHours()),
        hh: pad(((d.getHours() + 11) % 12) + 1), h: String(((d.getHours() + 11) % 12) + 1),
        mm: pad(d.getMinutes()), m: String(d.getMinutes()),
        ss: pad(d.getSeconds()), s: String(d.getSeconds()),
        SSS: pad(d.getMilliseconds(), 3),
        A: d.getHours() < 12 ? 'AM' : 'PM', a: d.getHours() < 12 ? 'am' : 'pm'
      };
      return fmtStr.replace(/YYYY|YY|MM|M|DD|D|HH|H|hh|h|mm|m|ss|s|SSS|A|a/g, (t) => tokens[t]);
    },
    add: (amount, unit) => { const nd = new Date(d.getTime()); const u = String(unit || ''); const n = amount; if (u.startsWith('day') || u === 'd') nd.setDate(nd.getDate() + n); else if (u.startsWith('hour')) nd.setHours(nd.getHours() + n); else if (u.startsWith('minute')) nd.setMinutes(nd.getMinutes() + n); else if (u.startsWith('second')) nd.setSeconds(nd.getSeconds() + n); else if (u.startsWith('month')) nd.setMonth(nd.getMonth() + n); else if (u.startsWith('year')) nd.setFullYear(nd.getFullYear() + n); else if (u.startsWith('week')) nd.setDate(nd.getDate() + 7 * n); else if (u === 'ms' || u.startsWith('millisecond')) nd.setTime(nd.getTime() + n); return __moment(nd); },
    subtract: (amount, unit) => api.add(-amount, unit),
    startOf: (unit) => { const nd = new Date(d.getTime()); if (unit === 'day') nd.setHours(0, 0, 0, 0); else if (unit === 'month') { nd.setDate(1); nd.setHours(0, 0, 0, 0); } else if (unit === 'year') { nd.setMonth(0, 1); nd.setHours(0, 0, 0, 0); } else if (unit === 'hour') nd.setMinutes(0, 0, 0); else if (unit === 'minute') nd.setSeconds(0, 0); return __moment(nd); },
    endOf: (unit) => api.startOf(unit).add(1, unit === 'day' ? 'days' : unit).subtract(1, 'ms'),
    diff: (other, unit) => { const ms = d.getTime() - __moment(other).valueOf(); if (unit === 'days' || unit === 'day') return Math.floor(ms / 86400000); if (unit === 'hours') return Math.floor(ms / 3600000); if (unit === 'minutes') return Math.floor(ms / 60000); if (unit === 'seconds') return Math.floor(ms / 1000); return ms; }
  };
  return api;
}
__moment.utc = (input) => __moment(input);
__moment.now = () => Date.now();
globalThis.moment = __moment;

// --------------------------------------------------------------- uuid etc.
function __uuidV4() {
  const bytes = [];
  for (let i = 0; i < 16; i++) bytes.push(Math.floor(Math.random() * 256));
  bytes[6] = (bytes[6] & 0x0f) | 0x40;
  bytes[8] = (bytes[8] & 0x3f) | 0x80;
  const h = __hexEncodeBytes(bytes);
  return h.slice(0, 8) + '-' + h.slice(8, 12) + '-' + h.slice(12, 16) + '-' + h.slice(16, 20) + '-' + h.slice(20);
}
const __uuidModule = { v4: __uuidV4, v1: () => { throw new Error('uuid.v1 is not supported by the bru-rs JS runtime'); }, NIL: '00000000-0000-0000-0000-000000000000', validate: (s) => /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(s) };
function __nanoid(size) {
  const alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_-';
  let out = '';
  const n = size || 21;
  for (let i = 0; i < n; i++) out += alphabet[Math.floor(Math.random() * alphabet.length)];
  return out;
}
globalThis.nanoid = __nanoid;

// -------------------------------------------------------------------- path
const __path = {
  sep: '/',
  join: function () { return __path.normalize(Array.prototype.slice.call(arguments).filter((s) => s !== '').join('/')); },
  resolve: function () { const parts = Array.prototype.slice.call(arguments); let out = ''; for (const p of parts) { if (p.startsWith('/')) out = p; else out = out + '/' + p; } return __path.normalize(out || '/'); },
  normalize: (p) => { const isAbs = p.startsWith('/'); const out = []; for (const seg of p.split('/')) { if (seg === '' || seg === '.') continue; if (seg === '..') { out.pop(); continue; } out.push(seg); } const joined = (isAbs ? '/' : '') + out.join('/'); return joined === '' ? (isAbs ? '/' : '.') : joined; },
  basename: (p, ext) => { let b = p.split('/').filter((s) => s.length).pop() || ''; if (ext && b.endsWith(ext)) b = b.slice(0, -ext.length); return b; },
  dirname: (p) => { const idx = p.lastIndexOf('/'); if (idx < 0) return '.'; if (idx === 0) return '/'; return p.slice(0, idx); },
  extname: (p) => { const b = __path.basename(p); const idx = b.lastIndexOf('.'); return idx > 0 ? b.slice(idx) : ''; },
  isAbsolute: (p) => p.startsWith('/'),
  parse: (p) => ({ root: p.startsWith('/') ? '/' : '', dir: __path.dirname(p), base: __path.basename(p), ext: __path.extname(p), name: __path.basename(p, __path.extname(p)) }),
  relative: (from, to) => { throw new Error('path.relative is not supported by the bru-rs JS runtime'); }
};
__path.posix = __path;

// ------------------------------------------------------------ runtime state
const __state = {
  scopes: null,
  req: null,          // { method, url, headers, body, hasBody }
  res: null,          // { status, statusText, headers, body, bodyText, responseTime }
  runner: { skip: false, stop: false, nextCalled: false, next: null },
  tests: [],
  pendingTests: [],
  console: [],
  timers: [],
  nextTimerId: 1,
  sendRequests: [],
  nextSendId: 1
};
globalThis.__state = __state;
globalThis.__bru_done = false;
globalThis.__script_error = null;

globalThis.setTimeout = function (cb, ms) {
  const args = Array.prototype.slice.call(arguments, 2);
  const id = __state.nextTimerId++;
  __state.timers.push({ id: id, cb: cb, args: args, cleared: false });
  return id;
};
globalThis.clearTimeout = function (id) {
  __state.timers.forEach((t) => { if (t.id === id) t.cleared = true; });
};
globalThis.setInterval = function (cb, ms) {
  // One-shot approximation: interval callbacks fire once when timers drain.
  return globalThis.setTimeout(cb, ms);
};
globalThis.clearInterval = globalThis.clearTimeout;
if (typeof globalThis.queueMicrotask !== 'function') {
  globalThis.queueMicrotask = (cb) => Promise.resolve().then(cb);
}
// Called by the Rust host when the job queue is empty: fire pending timer
// callbacks (delays are not honoured; callbacks run as soon as the queue
// drains). Returns how many callbacks fired.
globalThis.__bru_fire_timers = function () {
  const pending = __state.timers.filter((t) => !t.cleared);
  __state.timers = __state.timers.filter((t) => t.cleared);
  for (const t of pending) {
    try { if (typeof t.cb === 'function') t.cb.apply(null, t.args); }
    catch (e) { if (globalThis.__script_error == null) globalThis.__script_error = (e && e.message) || String(e); }
  }
  return pending.length;
};

globalThis.console = {
  log: function () { __state.console.push(Array.prototype.map.call(arguments, __formatArg).join(' ')); },
  info: function () { __state.console.push(Array.prototype.map.call(arguments, __formatArg).join(' ')); },
  warn: function () { __state.console.push(Array.prototype.map.call(arguments, __formatArg).join(' ')); },
  debug: function () { __state.console.push(Array.prototype.map.call(arguments, __formatArg).join(' ')); },
  error: function () { __state.console.push(Array.prototype.map.call(arguments, __formatArg).join(' ')); }
};

// ---------------------------------------------------------------- test()
globalThis.test = function (name, fn) {
  // Reserve the result slot at registration time so __state.tests stays in
  // declaration order: a synchronously-throwing callback would otherwise be
  // recorded immediately, while passing (awaited) callbacks are recorded in
  // a later microtask, scrambling the order.
  const slot = { name: String(name), status: 'pass', error: null };
  __state.tests.push(slot);
  const p = (async () => {
    try {
      await fn();
      slot.status = 'pass';
      slot.error = null;
    } catch (e) {
      slot.status = 'fail';
      slot.error = (e && e.message) ? e.message : 'An unexpected error occurred.';
    }
  })();
  p.__settled = false;
  p.then(() => { p.__settled = true; }, () => { p.__settled = true; });
  __state.pendingTests.push(p);
  return p;
};

// ------------------------------------------------------------- interpolate
function __combinedVars() {
  const s = __state.scopes;
  return Object.assign({}, s.global_env_vars, s.collection_vars, s.env_vars, s.folder_vars, s.request_vars, s.runtime_vars);
}
function __lookupVar(key) {
  const s = __state.scopes;
  if (key.startsWith('process.env.')) {
    return s.process_env[key.slice('process.env.'.length)];
  }
  const combined = __combinedVars();
  if (Object.prototype.hasOwnProperty.call(combined, key)) return combined[key];
  // dotted path traversal ({{user.name}})
  const parts = key.split('.');
  let cur = combined[parts[0]];
  if (cur === undefined) return undefined;
  for (let i = 1; i < parts.length; i++) {
    if (cur === null || typeof cur !== 'object') return undefined;
    cur = cur[parts[i]];
  }
  return cur;
}
function __interpolateString(str) {
  return String(str).replace(/\{\{\s*([^{}]+?)\s*\}\}/g, (m, key) => {
    const v = __lookupVar(key.trim());
    if (v === undefined || v === null) return m;
    return typeof v === 'object' ? JSON.stringify(v) : String(v);
  });
}
function __interpolateValue(v) {
  if (typeof v === 'string') return __interpolateString(v);
  if (Array.isArray(v)) return v.map(__interpolateValue);
  if (v && typeof v === 'object') {
    const out = {};
    for (const k of Object.keys(v)) out[k] = __interpolateValue(v[k]);
    return out;
  }
  return v;
}
const __varNameRe = /^[\w-.]*$/;
function __assertValidVarName(key) {
  if (!__varNameRe.test(key)) {
    throw new Error('Variable name: "' + key + '" contains invalid characters! Names must only contain alpha-numeric characters, "-", "_", "."');
  }
}
function __readVar(scopeObj, key) {
  if (!Object.prototype.hasOwnProperty.call(scopeObj, key)) return undefined;
  return __interpolateValue(scopeObj[key]);
}

// ------------------------------------------------------------- sendRequest
// bru.sendRequest: the actual HTTP is performed by the Rust host
// (Executor::send_script_request) because QuickJS has no network.
// The prelude queues a cleaned copy of the config; the host polls
// __bru_pending_send_requests() while driving the job queue, performs
// the request, and settles the promise via
// __bru_complete_send_request(), implementing the original's
// callback contract (bruno-requests/src/scripting/send-request.ts):
// without a callback the promise rejects on any failure (including
// non-2xx); with a callback, failures are delivered as
// callback(error, null) with error.status normalized from the
// response status, and the promise resolves with undefined unless
// the callback itself throws.
function __cleanSendConfig(cfg) {
  try {
    return JSON.parse(JSON.stringify(cfg, (k, v) => (typeof v === 'function' || typeof v === 'undefined') ? undefined : v));
  } catch (e) {
    return {};
  }
}
function __sendRequest(options, callback) {
  let cfg;
  if (typeof options === 'string') {
    cfg = { url: options };
  } else if (options && typeof options === 'object') {
    cfg = options;
  } else {
    return Promise.reject(new Error('bru.sendRequest: argument must be a url string or a request config object'));
  }
  const entry = {
    id: __state.nextSendId++,
    config: __cleanSendConfig(cfg),
    callback: (typeof callback === 'function') ? callback : null,
    resolve: null,
    reject: null,
    settled: false
  };
  const p = new Promise((resolve, reject) => { entry.resolve = resolve; entry.reject = reject; });
  __state.sendRequests.push(entry);
  return p;
}
globalThis.__bru_pending_send_requests = function () {
  return JSON.stringify(__state.sendRequests.filter((e) => !e.settled).map((e) => ({ id: e.id, config: e.config })));
};
globalThis.__bru_complete_send_request = async function (id, ok, payloadJson) {
  const entry = __state.sendRequests.find((e) => e.id === id);
  if (!entry || entry.settled) return;
  entry.settled = true;
  const payload = JSON.parse(payloadJson);
  if (ok) {
    if (entry.callback) {
      try {
        await entry.callback(null, payload);
        entry.resolve(payload);
      } catch (e) {
        entry.reject(e);
      }
    } else {
      entry.resolve(payload);
    }
  } else {
    const err = new Error(payload.message || 'Request failed');
    if (payload.status !== undefined && payload.status !== null) err.status = payload.status;
    if (payload.response) err.response = payload.response;
    if (entry.callback) {
      try {
        await entry.callback(err, null);
        entry.resolve(undefined);
      } catch (e) {
        entry.reject(e);
      }
    } else {
      entry.reject(err);
    }
  }
};

// --------------------------------------------------------------------- bru
function __makeBru() {
  const s = () => __state.scopes;
  const bru = {
    runner: {
      skipRequest: () => { __state.runner.skip = true; },
      stopExecution: () => { __state.runner.stop = true; },
      setNextRequest: (name) => { __state.runner.nextCalled = true; __state.runner.next = (name === undefined ? null : name); }
    },
    setNextRequest: (name) => { bru.runner.setNextRequest(name); },
    getVar: (key) => { __assertValidVarName(key); return __readVar(s().runtime_vars, key); },
    setVar: (key, value) => {
      if (!key) throw new Error('Creating a variable without specifying a name is not allowed.');
      __assertValidVarName(key);
      s().runtime_vars[key] = value;
    },
    deleteVar: (key) => { delete s().runtime_vars[key]; },
    hasVar: (key) => Object.prototype.hasOwnProperty.call(s().runtime_vars, key),
    getAllVars: () => Object.assign({}, s().runtime_vars),
    deleteAllVars: () => { __state.scopes.runtime_vars = {}; },
    getEnvVar: (key) => __readVar(s().env_vars, key),
    setEnvVar: (key, value) => {
      if (!key) throw new Error('Creating a env variable without specifying a name is not allowed.');
      __assertValidVarName(key);
      s().env_vars[key] = value;
    },
    deleteEnvVar: (key) => { if (key !== '__name__') delete s().env_vars[key]; },
    hasEnvVar: (key) => Object.prototype.hasOwnProperty.call(s().env_vars, key),
    getAllEnvVars: () => { const v = Object.assign({}, s().env_vars); delete v.__name__; return v; },
    deleteAllEnvVars: () => { const name = s().env_vars.__name__; __state.scopes.env_vars = {}; if (name !== undefined) __state.scopes.env_vars.__name__ = name; },
    getEnvName: () => s().env_vars.__name__,
    getGlobalEnvVar: (key) => (key === '__name__' ? undefined : __readVar(s().global_env_vars, key)),
    setGlobalEnvVar: (key, value) => {
      if (!key) throw new Error('Creating a env variable without specifying a name is not allowed.');
      __assertValidVarName(key);
      if (key === '__name__') return;
      s().global_env_vars[key] = value;
    },
    deleteGlobalEnvVar: (key) => { if (key !== '__name__') delete s().global_env_vars[key]; },
    hasGlobalEnvVar: (key) => key !== '__name__' && Object.prototype.hasOwnProperty.call(s().global_env_vars, key),
    getAllGlobalEnvVars: () => { const v = Object.assign({}, s().global_env_vars); delete v.__name__; return v; },
    deleteAllGlobalEnvVars: () => { __state.scopes.global_env_vars = {}; },
    getCollectionVar: (key) => __readVar(s().collection_vars, key),
    setCollectionVar: (key, value) => {
      if (!key) throw new Error('Creating a variable without specifying a name is not allowed.');
      __assertValidVarName(key);
      s().collection_vars[key] = value;
    },
    deleteCollectionVar: (key) => { delete s().collection_vars[key]; },
    hasCollectionVar: (key) => Object.prototype.hasOwnProperty.call(s().collection_vars, key),
    getAllCollectionVars: () => Object.assign({}, s().collection_vars),
    deleteAllCollectionVars: () => { __state.scopes.collection_vars = {}; },
    getFolderVar: (key) => __readVar(s().folder_vars, key),
    getRequestVar: (key) => __readVar(s().request_vars, key),
    getProcessEnv: (key) => s().process_env[key],
    getCollectionName: () => s().collection_vars.__name__,
    getCollectionPath: () => s().collection_vars.__path__,
    cwd: () => s().collection_vars.__path__,
    getGlobalEnvName: () => s().global_env_vars.__name__,
    interpolate: (strOrObj) => {
      if (!strOrObj) return strOrObj;
      if (typeof strOrObj === 'object') return __interpolateValue(__cloneDeep(strOrObj));
      return __interpolateString(strOrObj);
    },
    sleep: (ms) => new Promise((resolve) => globalThis.setTimeout(resolve, ms)),
    isSafeMode: () => true,
    sendRequest: (options, callback) => __sendRequest(options, callback),
    runRequest: () => { throw new Error('bru.runRequest() is not supported by the bru-rs JS runtime'); },
    getTestResults: async () => {
      const results = __state.tests.map((t) => ({ status: t.status, description: t.name, error: t.error }));
      return {
        summary: { total: results.length, passed: results.filter((r) => r.status === 'pass').length, failed: results.filter((r) => r.status === 'fail').length, skipped: 0 },
        results: results
      };
    },
    getAssertionResults: async () => ({ summary: { total: 0, passed: 0, failed: 0, skipped: 0 }, results: [] }),
    utils: {
      minifyJson: (json) => {
        if (json === null || json === undefined) throw new Error('Failed to minify');
        if (typeof json === 'object') return JSON.stringify(json);
        if (typeof json === 'string') {
          const trimmed = json.trim();
          if (trimmed === '') return trimmed;
          try { return JSON.stringify(JSON.parse(trimmed)); } catch (e) { throw new Error('Failed to minify: ' + e.message); }
        }
        throw new TypeError('minifyJson expects a string or object');
      },
      minifyXml: (xml) => {
        if (xml === null || xml === undefined) throw new Error('Failed to minify');
        if (typeof xml !== 'string') throw new TypeError('minifyXml expects a string');
        return xml.replace(/>\s+</g, '><').trim();
      }
    },
    cookies: {
      get: () => { throw new Error('bru.cookies is not supported by the bru-rs JS runtime'); },
      set: () => { throw new Error('bru.cookies is not supported by the bru-rs JS runtime'); },
      clear: () => { throw new Error('bru.cookies is not supported by the bru-rs JS runtime'); },
      jar: () => { throw new Error('bru.cookies is not supported by the bru-rs JS runtime'); }
    }
  };
  return bru;
}

// --------------------------------------------------------------------- req
function __contentType(headers) {
  for (const k of Object.keys(headers || {})) {
    if (k.toLowerCase() === 'content-type') return String(headers[k]);
  }
  return '';
}
function __isJsonReq() { return __contentType(__state.req.headers).includes('json'); }
function __makeReq() {
  const st = () => __state.req;
  const req = {
    getUrl: () => st().url,
    setUrl: (url) => { st().url = String(url); },
    getMethod: () => st().method,
    setMethod: (method) => { st().method = String(method); },
    getHeaders: () => st().headers,
    setHeaders: (headers) => { st().headers = Object.assign({}, headers); },
    getHeader: (name) => st().headers[name],
    setHeader: (name, value) => { st().headers[name] = value; },
    deleteHeader: (name) => { delete st().headers[name]; },
    deleteHeaders: (names) => { (names || []).forEach((n) => delete st().headers[n]); },
    getBody: (options) => {
      const body = st().hasBody ? st().body : undefined;
      if (options && options.raw) {
        if (body === undefined || body === null) return body;
        return typeof body === 'string' ? body : JSON.stringify(body);
      }
      if (typeof body === 'string' && __isJsonReq()) {
        try { return JSON.parse(body); } catch (e) { return body; }
      }
      return body;
    },
    setBody: (data, options) => {
      if (data instanceof Uint8Array) {
        st().body = data instanceof Buffer ? data.toString('utf-8') : __utf8Decode(Array.from(data));
      } else {
        st().body = data;
      }
      st().hasBody = data !== undefined;
    },
    getAuthMode: () => {
      const headers = st().headers || {};
      const auth = headers['Authorization'] || headers['authorization'] || '';
      if (typeof auth === 'string' && auth.startsWith('Bearer')) return 'bearer';
      if (typeof auth === 'string' && auth.startsWith('Basic')) return 'basic';
      if (headers['X-WSSE'] || headers['x-wsse']) return 'wsse';
      return 'none';
    },
    getHost: () => {
      const m = /^[a-zA-Z][a-zA-Z0-9+.-]*:\/\/([^/?#]+)/.exec(st().url || '');
      return m ? m[1] : '';
    },
    getPath: () => {
      const m = /^[a-zA-Z][a-zA-Z0-9+.-]*:\/\/[^/?#]*([^?#]*)/.exec(st().url || '');
      return m ? m[1] : '';
    },
    getQueryString: () => {
      const idx = (st().url || '').indexOf('?');
      if (idx < 0) return '';
      const rest = (st().url).slice(idx + 1);
      const hash = rest.indexOf('#');
      return hash < 0 ? rest : rest.slice(0, hash);
    },
    getName: () => st().name,
    getTimeout: () => st().timeout,
    setTimeout: (timeout) => { st().timeout = timeout; },
    setMaxRedirects: (n) => { st().maxRedirects = n; }
  };
  Object.defineProperty(req, 'url', { get: () => st().url, configurable: true });
  Object.defineProperty(req, 'method', { get: () => st().method, configurable: true });
  Object.defineProperty(req, 'headers', { get: () => st().headers, configurable: true });
  Object.defineProperty(req, 'body', { get: () => req.getBody(), configurable: true });
  return req;
}

// --------------------------------------------------------------------- res
function __makeRes() {
  const st = () => __state.res;
  const callable = function (path) {
    const args = Array.prototype.slice.call(arguments);
    return __bqGet.apply(null, [st() ? st().body : null].concat(args));
  };
  callable.getStatus = () => (st() ? st().status : null);
  callable.getStatusText = () => (st() ? st().statusText : null);
  callable.getHeader = (name) => {
    if (!st() || typeof name !== 'string') return null;
    const v = st().headers[name.toLowerCase()];
    return v === undefined ? null : v;
  };
  callable.getHeaders = () => (st() ? st().headers : null);
  callable.getBody = () => (st() ? st().body : null);
  callable.setBody = (data) => { if (st()) st().body = __cloneDeep(data); };
  callable.getResponseTime = () => (st() ? st().responseTime : null);
  callable.getUrl = () => null;
  callable.getSize = () => {
    if (!st()) return { header: 0, body: 0, total: 0 };
    const bodyStr = typeof st().body === 'string' ? st().body : JSON.stringify(st().body || '');
    const bodySize = __utf8Encode(bodyStr || '').length;
    const headerLines = ['HTTP/1.1 ' + st().status + ' ' + st().statusText]
      .concat(Object.entries(st().headers || {}).map(([k, v]) => k + ': ' + v)).join('\r\n');
    const headerSize = __utf8Encode(headerLines).length;
    return { header: headerSize, body: bodySize, total: headerSize + bodySize };
  };
  Object.defineProperty(callable, 'status', { get: () => (st() ? st().status : null), configurable: true });
  Object.defineProperty(callable, 'statusText', { get: () => (st() ? st().statusText : null), configurable: true });
  Object.defineProperty(callable, 'headers', { get: () => (st() ? st().headers : null), configurable: true });
  Object.defineProperty(callable, 'body', { get: () => (st() ? st().body : null), configurable: true });
  Object.defineProperty(callable, 'responseTime', { get: () => (st() ? st().responseTime : null), configurable: true });
  return callable;
}

// ----------------------------------------------------------------- require
const __jwtModule = {
  decode: (token) => {
    try {
      const parts = String(token).split('.');
      if (parts.length < 2) return null;
      const b64 = parts[1].replace(/-/g, '+').replace(/_/g, '/');
      return JSON.parse(__utf8Decode(__b64DecodeBytes(b64)));
    } catch (e) { return null; }
  },
  sign: () => { throw new Error('jsonwebtoken.sign is not supported by the bru-rs JS runtime'); },
  verify: () => { throw new Error('jsonwebtoken.verify is not supported by the bru-rs JS runtime'); }
};
const __unsupportedBundled = ['axios', 'cheerio', 'xml2js', 'ajv', 'ajv-formats', 'tv4', 'node-fetch', 'xml-formatter', 'yaml', 'json-query', 'crypto', 'fs', 'os', 'http', 'https', 'net', 'child_process'];
globalThis.require = function (mod) {
  switch (mod) {
    case 'lodash': return _;
    case 'moment': return __moment;
    case 'chai': return { expect: expect, assert: assert };
    case 'crypto-js': return CryptoJS;
    case 'uuid': return __uuidModule;
    case 'nanoid': return { nanoid: __nanoid };
    case 'buffer': return { Buffer: Buffer };
    case 'btoa': return globalThis.btoa;
    case 'atob': return globalThis.atob;
    case 'path': return __path;
    case 'jsonwebtoken': return __jwtModule;
    default:
      if (typeof mod === 'string' && (mod.startsWith('.') || mod.startsWith('/'))) {
        throw new Error("Cannot find module '" + mod + "': local file modules are not supported by the bru-rs JS runtime (the module contract carries no collection path)");
      }
      if (__unsupportedBundled.includes(mod)) {
        throw new Error("Cannot find module '" + mod + "': the module is bundled by bruno-js but is not supported by the bru-rs JS runtime");
      }
      throw new Error("Cannot find module '" + mod + "'");
  }
};
globalThis.requireObject = {
  'lodash': _, 'moment': __moment, 'chai': { expect: expect, assert: assert },
  'crypto-js': CryptoJS, 'uuid': __uuidModule, 'nanoid': { nanoid: __nanoid },
  'buffer': { Buffer: Buffer }, 'btoa': globalThis.btoa, 'atob': globalThis.atob,
  'path': __path, 'jsonwebtoken': __jwtModule
};

// --------------------------------------------------------- host entrypoints
globalThis.__bru_init = function (payload) {
  __state.scopes = payload.scopes;
  __state.req = payload.request
    ? { method: payload.request.method, url: payload.request.url, headers: payload.request.headers || {}, body: payload.request.body, hasBody: !!payload.request.has_body }
    : { method: 'GET', url: '', headers: {}, body: null, hasBody: false };
  __state.res = payload.response
    ? { status: payload.response.status, statusText: payload.response.status_text, headers: payload.response.headers || {}, body: payload.response.body, bodyText: payload.response.body_text, responseTime: payload.response.response_time_ms }
    : null;
  globalThis.bru = __makeBru();
  globalThis.req = __makeReq();
  globalThis.res = __makeRes();
  const procEnv = {};
  for (const k of Object.keys(payload.scopes.process_env || {})) {
    const v = payload.scopes.process_env[k];
    procEnv[k] = typeof v === 'string' ? v : (v === null || v === undefined ? '' : String(v));
  }
  globalThis.process = { env: procEnv };
};

globalThis.__bru_finish = function (err) {
  if (err != null && globalThis.__script_error == null) {
    globalThis.__script_error = (err && err.message) ? err.message : String(err);
  }
  (async () => {
    // Wait for every registered test() to settle (timers are fired by the
    // host loop in __bru_fire_timers while this drain is pending).
    while (__state.pendingTests.some((p) => !p.__settled)) {
      await Promise.all(__state.pendingTests.slice());
    }
    __state.pendingTests = [];
    globalThis.__bru_done = true;
  })();
};

function __safeJsonClone(v) {
  const seen = new Set();
  return JSON.parse(JSON.stringify(v, (key, val) => {
    if (typeof val === 'object' && val !== null) {
      if (seen.has(val)) return undefined;
      seen.add(val);
    }
    if (typeof val === 'function' || typeof val === 'symbol' || typeof val === 'bigint') return undefined;
    return val;
  }));
}
globalThis.__bru_extract = function () {
  const out = {
    scriptError: globalThis.__script_error,
    scopes: __safeJsonClone(__state.scopes),
    request: {
      method: __state.req.method,
      url: __state.req.url,
      headers: __safeJsonClone(__state.req.headers),
      body: __state.req.hasBody ? __safeJsonClone(__state.req.body === undefined ? null : __state.req.body) : null,
      hasBody: !!__state.req.hasBody
    },
    runner: {
      skip: __state.runner.skip,
      stop: __state.runner.stop,
      nextCalled: __state.runner.nextCalled,
      next: __state.runner.next
    },
    tests: __state.tests,
    console: __state.console
  };
  return JSON.stringify(out);
};
