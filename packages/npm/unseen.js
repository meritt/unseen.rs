const VERSION = '@VERSION@';
const MAX_INPUT_BYTES = 100 << 20;
const STATUS = ['ok', 'unsupported_type', 'too_large', 'malformed', 'verify_failed', 'binary', 'cancelled', 'invalid_argument', 'internal', 'too_complex'];
const REASONS = [
  'none', 'bom', 'noncharacter', 'unassigned', 'private_use', 'bidi_control', 'join_control',
  'variation_selector', 'format', 'detached_mark', 'trailing_space', 'homoglyph', 'line_break',
  'invalid_utf8', 'control', 'mark_overflow',
];
const EDIT_REASONS = 12;
const REPORT_SIZE = 136;
const SPANS = 24;
const BYTES = SPANS + 4 * EDIT_REASONS;
const AT = BYTES + 4 * EDIT_REASONS;
const decoder = new TextDecoder('utf-8', { fatal: true });
const encoder = new TextEncoder();

function failure(code, at) {
  const error = code === 'invalid_argument' ? new TypeError(code) : new Error(code);
  error.code = code;
  if (at) error.at = at;
  return error;
}

export async function load(source = new URL('./unseen.wasm', import.meta.url)) {
  return new Unseen(await compile(source));
}

async function compile(source) {
  if (source instanceof WebAssembly.Module) return source;
  if (typeof source === 'string') source = new URL(source, import.meta.url);
  if (source instanceof URL) {
    if (source.protocol === 'file:') {
      const { readFile } = await import('node:fs/promises');
      return WebAssembly.compile(await readFile(source));
    }
    source = fetch(source);
  }
  if (source instanceof Promise || source instanceof Response) {
    return WebAssembly.compileStreaming(source);
  }
  return WebAssembly.compile(source);
}

const bufferLength = Object.getOwnPropertyDescriptor(ArrayBuffer.prototype, 'byteLength').get;

function byteView(input) {
  try {
    if (ArrayBuffer.isView(input)) return new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
    return new Uint8Array(input, 0, bufferLength.call(input));
  } catch {
    throw failure('invalid_argument');
  }
}

function utf8Width(c) {
  return c < 0x80 ? 1 : c < 0x800 ? 2 : c < 0x10000 ? 3 : 4;
}

function encodedSize(s) {
  if (s.length > MAX_INPUT_BYTES) throw failure('too_large');
  let n = 0;
  for (let i = 0; i < s.length; ) {
    const c = s.codePointAt(i);
    i += c > 0xffff ? 2 : 1;
    n += utf8Width(c);
    if (n > MAX_INPUT_BYTES) throw failure('too_large');
  }
  return n;
}

function writeText(s, bytes) {
  bytes.set(encoder.encode(s));
  if (s.isWellFormed()) return;
  for (let i = 0, n = 0; i < s.length; ) {
    const c = s.codePointAt(i);
    i += c > 0xffff ? 2 : 1;
    if (c >= 0xd800 && c <= 0xdfff) bytes[n] = 0xed;
    n += utf8Width(c);
  }
}

function unitCursor(s) {
  let unit = 0;
  let byte = 0;
  return (target) => {
    while (byte < target) {
      const c = s.codePointAt(unit);
      byte += utf8Width(c);
      unit += c > 0xffff ? 2 : 1;
    }
    return unit;
  };
}

function readReport(buffer, out, text) {
  const view = new DataView(buffer);
  const field = (address) => view.getUint32(address, true);
  const unit = text === undefined ? (offset) => offset : unitCursor(text);
  const fragment = (address) => {
    const start = unit(field(address));
    const end = unit(field(address + 4));
    const reason = REASONS[field(address + 8)] ?? 'unknown';
    const replacement = field(address + 12);
    const f = { start, end, reason };
    if (replacement !== 0) f.with = String.fromCodePoint(replacement);
    return f;
  };
  const status = field(out);
  if (status !== 0) {
    const at = field(out + AT + 8) === 0 ? undefined : fragment(out + AT);
    throw failure(STATUS[status] ?? 'internal', at);
  }
  const output = new Uint8Array(buffer, field(out + 4), field(out + 8));
  const first = field(out + 12);
  const edits = Array.from({ length: field(out + 16) }, (_, i) => fragment(first + i * 16));
  const totals = {};
  for (let i = 0; i < EDIT_REASONS; i++) {
    totals[REASONS[i + 1]] = { spans: field(out + SPANS + 4 * i), bytes: field(out + BYTES + 4 * i) };
  }
  return {
    output: text === undefined ? output.slice() : decoder.decode(output),
    edits,
    truncated: view.getUint8(out + 20) !== 0,
    totals,
  };
}

function cString(memory, p) {
  const bytes = new Uint8Array(memory.buffer);
  const start = p >>> 0;
  const end = bytes.indexOf(0, start);
  if (end < 0) throw failure('version');
  return decoder.decode(bytes.subarray(start, end));
}

class Unseen {
  #module;
  #exports;

  constructor(module) {
    this.#module = module;
    this.#start();
    this.version = VERSION;
  }

  #start() {
    const x = this.#call(() => new WebAssembly.Instance(this.#module, {}).exports);
    if (typeof x.unseen_version !== 'function' || cString(x.memory, this.#call(x.unseen_version)) !== VERSION) {
      throw failure('version');
    }
    this.unicodeVersion = cString(x.memory, this.#call(x.unseen_unicode_version));
    this.#exports = x;
    return x;
  }

  #call(fn, ...args) {
    try {
      return fn(...args);
    } catch {
      this.#exports = undefined;
      throw failure('internal');
    }
  }

  scan(input) {
    const text = typeof input === 'string';
    const bytes = text ? undefined : byteView(input);
    const size = text ? encodedSize(input) : bytes.byteLength;
    if (size > MAX_INPUT_BYTES) throw failure('too_large');
    const x = this.#exports ?? this.#start();
    let out = 0;
    let p = 0;
    let filled = false;
    try {
      out = this.#call(x.unseen_alloc, REPORT_SIZE) >>> 0;
      if (out === 0) throw failure('internal');
      if (size > 0) {
        p = this.#call(x.unseen_alloc, size) >>> 0;
        if (p === 0) throw failure('internal');
        const target = new Uint8Array(x.memory.buffer, p, size);
        if (text) writeText(input, target);
        else target.set(bytes);
      }
      this.#call(x.unseen_sanitize_text_report, p, size, 0, 0, out);
      filled = true;
      return readReport(x.memory.buffer, out, text ? input : undefined);
    } catch (err) {
      if (STATUS.includes(err.code)) throw err;
      throw failure('internal');
    } finally {
      if (this.#exports) {
        if (filled) this.#call(x.unseen_report_free, out);
        if (p) this.#call(x.unseen_dealloc, p, size);
        if (out) this.#call(x.unseen_dealloc, out, REPORT_SIZE);
      }
    }
  }
}
