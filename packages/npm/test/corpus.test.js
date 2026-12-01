import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { resolve } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { runInNewContext } from 'node:vm';

const consumer = process.env.UNSEEN_PACKAGE;

async function entry() {
  if (!consumer) return new URL('../dist/unseen.js', import.meta.url).href;
  const manifest = resolve(consumer, 'package.json');
  const deps = Object.keys(JSON.parse(await readFile(manifest, 'utf8')).dependencies);
  const name = deps.find((d) => /^(@[^/]+\/)?unseen-wasm$/.test(d));
  return pathToFileURL(createRequire(manifest).resolve(name)).href;
}

const moduleURL = await entry();
const { load } = await import(moduleURL);
const wasmURL = new URL('./unseen.wasm', moduleURL);

const unseen = await load();

const corpusDir =
  process.env.UNSEEN_CORPUS ?? fileURLToPath(new URL('../../../testdata/textcorpus/', import.meta.url));

async function corpus(file) {
  const value = JSON.parse(await readFile(`${corpusDir}/${file}`, 'utf8'));
  assert.equal(value.format, 1);
  return value;
}

const encoder = new TextEncoder();
const hex = (b) => Buffer.from(b).toString('hex');
const sha256 = (b) => createHash('sha256').update(b).digest('hex');

function expand(input) {
  const length = input.reduce((n, part) => n + part.hex.length / 2 * part.repeat, 0);
  const bytes = Buffer.allocUnsafe(length);
  let at = 0;
  for (const part of input) {
    const pattern = Buffer.from(part.hex, 'hex');
    const end = at + pattern.length * part.repeat;
    if (end > at) bytes.fill(pattern, at, end);
    at = end;
  }
  return bytes;
}

function checkOutput(name, want, got) {
  assert.equal(got.length, want.output.len, `${name}: output length`);
  assert.equal(sha256(got), want.output.sha256, `${name}: output digest`);
  if (want.output.hex !== undefined) assert.equal(hex(got), want.output.hex, `${name}: output bytes`);
}

function refusal(f) {
  try {
    return { value: f() };
  } catch (err) {
    if (!(err instanceof Error) || !err.code) throw err;
    return { err };
  }
}

function checkReport(name, input, want) {
  const { value: report, err } = refusal(() => unseen.scan(input));
  if (want.result !== 'ok') {
    assert.equal(err?.code, want.result, `${name}: report result`);
    if (err.at) assert.ok(err.at.start < err.at.end && err.at.end <= input.length, `${name}: refusal bounds`);
    return;
  }
  assert.ok(report, `${name}: report refused with ${err?.code}`);
  checkOutput(name, want, report.output);
  const parts = [];
  const listed = {};
  let cursor = 0;
  for (const { start, end, reason, with: w } of report.edits) {
    assert.ok(cursor <= start && start < end && end <= input.length, `${name}: fragment order`);
    parts.push(input.subarray(cursor, start));
    if (w !== undefined) parts.push(encoder.encode(w));
    cursor = end;
    listed[reason] ??= { spans: 0, bytes: 0 };
    listed[reason].spans += 1;
    listed[reason].bytes += end - start;
  }
  parts.push(input.subarray(cursor));
  const rebuilt = Buffer.concat(parts);
  assert.equal(!rebuilt.equals(report.output), report.truncated, `${name}: input with edits applied`);
  if (!report.truncated) {
    for (const [reason, total] of Object.entries(report.totals)) {
      assert.deepEqual(total, listed[reason] ?? { spans: 0, bytes: 0 }, `${name}: ${reason} total`);
    }
  }
}

test('text corpus cases', async () => {
  const c = await corpus('text.json');
  assert.equal(unseen.unicodeVersion, c.unicode_version);
  for (const { name, slow, input, want } of c.cases) {
    if (!slow) checkReport(name, expand(input), want);
  }
});

test('work budget exhaustion is distinct from malformed text', async () => {
  const c = await corpus('text.json');
  const exhausted = c.cases.find(({ name }) => name === 'work budget exhausted');
  assert.equal(exhausted.want.result, 'malformed', 'pinned S3 verdict');
  const { err } = refusal(() => unseen.scan(expand(exhausted.input)));
  assert.equal(err?.code, 'too_complex');
  assert.equal(err.at, undefined);
  assert.equal(unseen.scan('after refusal').output, 'after refusal');
});

test('report offsets', () => {
  const input = '\u{1F600}a\u{200B}b\u{202E}\u{1F469}\u{200D}\u{1F4BB}';
  const r = unseen.scan(input);
  assert.equal(r.output, '\u{1F600}ab\u{1F469}\u{200D}\u{1F4BB}');
  assert.deepEqual(r.edits, [
    { start: 3, end: 4, reason: 'format' },
    { start: 5, end: 6, reason: 'bidi_control' },
  ]);
  assert.equal(input.slice(3, 4), '\u{200B}');
  assert.deepEqual(r.totals.format, { spans: 1, bytes: 3 });
  assert.equal(r.truncated, false);

  const bytes = unseen.scan(encoder.encode(input));
  assert.deepEqual(bytes.edits, [
    { start: 5, end: 8, reason: 'format' },
    { start: 9, end: 12, reason: 'bidi_control' },
  ]);

  const { err } = refusal(() => unseen.scan('\u{1F600}\u{200B}x\0\0y'));
  assert.equal(err.code, 'malformed');
  assert.deepEqual(err.at, { start: 4, end: 6, reason: 'control' });
});

test('lone surrogates', () => {
  assert.throws(() => unseen.scan('a\u{D800}b'), { code: 'malformed' });
  assert.throws(() => unseen.scan('a\u{DC00}'), { code: 'malformed' });
  const at = (s) => refusal(() => unseen.scan(s)).err?.at;
  assert.deepEqual(at('\u{1F600}\u{200B}x\u{DC00}y'), { start: 4, end: 5, reason: 'invalid_utf8' });
  assert.deepEqual(at('\u{D83D}\u{D83D}\u{DE00}'), { start: 0, end: 1, reason: 'invalid_utf8' });
  assert.deepEqual(at('a\0\u{D800}b'), { start: 1, end: 3, reason: 'control' });
});

test('report edits', () => {
  const input = '\u{1F600} \u{430}pple.com \r\nx\u{2028}';
  const r = unseen.scan(input);
  assert.equal(r.output, '\u{1F600} apple.com\nx\n');
  assert.deepEqual(r.edits, [
    { start: 3, end: 4, reason: 'homoglyph', with: 'a' },
    { start: 12, end: 13, reason: 'trailing_space' },
    { start: 13, end: 14, reason: 'line_break' },
    { start: 16, end: 17, reason: 'line_break', with: '\n' },
  ]);
  assert.deepEqual(r.totals.homoglyph, { spans: 1, bytes: 2 });
  assert.deepEqual(r.totals.line_break, { spans: 2, bytes: 4 });
});

test('report cap', () => {
  const n = 100_005;
  const r = unseen.scan('a\u{200B}'.repeat(n));
  assert.equal(r.output, 'a'.repeat(n));
  assert.equal(r.edits.length, 100_000);
  assert.equal(r.truncated, true);
  assert.deepEqual(r.totals.format, { spans: n, bytes: 3 * n });
  assert.deepEqual(r.edits.at(-1), { start: 199_999, end: 200_000, reason: 'format' });
});

test('module version', async () => {
  const manifest = JSON.parse(await readFile(new URL('../package.json', import.meta.url), 'utf8'));
  assert.equal(unseen.version, manifest.version);
  const empty = new WebAssembly.Module(Uint8Array.of(0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00));
  await assert.rejects(load(empty), { code: 'version' });
});

test('strings round-trip', () => {
  assert.equal(unseen.scan('Съешь​ещё \u{1F469}‍\u{1F4BB}').output, 'Съешьещё \u{1F469}‍\u{1F4BB}');
  assert.throws(() => unseen.scan('a\0b'), { code: 'malformed' });
});

test('strings are encoded in full on fresh and reused memory', async () => {
  const engine = await load();
  const check = (input) => {
    const { output, edits } = engine.scan(input);
    assert.equal(output, input);
    assert.deepEqual(edits, []);
  };
  const tail = 'я'.repeat(258) + '\n';
  check(tail);
  engine.scan('q'.repeat(2000));
  check(tail);
  for (let n = 0; n < 300; n++) {
    for (const input of ['я'.repeat(n) + '\n', 'a'.repeat(n) + 'я', '€'.repeat(n) + 'a', '\u{1F600}'.repeat(n) + 'я']) {
      check(input);
    }
  }
});

test('byte buffers and view windows', () => {
  const bytes = encoder.encode('Привет');
  const framed = Uint8Array.of(0, ...bytes, 0);
  for (const input of [
    bytes.buffer,
    framed.subarray(1, -1),
    new DataView(framed.buffer, 1, bytes.length),
    new Uint16Array(bytes.buffer),
    runInNewContext('Uint8Array.from(bytes).buffer', { bytes }),
  ]) {
    assert.deepEqual(unseen.scan(input).output, bytes);
  }
  for (const input of [null, 1, {}, [], { buffer: bytes.buffer, byteLength: bytes.length }]) {
    assert.throws(() => unseen.scan(input), { name: 'TypeError', code: 'invalid_argument' });
  }
});

test('load from URL, Response, bytes and compiled module', async () => {
  const bytes = await readFile(wasmURL);
  const response = new Response(bytes, { headers: { 'Content-Type': 'application/wasm' } });
  const sources = [wasmURL, response, bytes, await WebAssembly.compile(bytes)];
  for (const source of sources) {
    const engine = await load(source);
    assert.equal(engine.version, unseen.version);
    assert.equal(engine.unicodeVersion, unseen.unicodeVersion);
    assert.deepEqual(engine.scan('ab\u200bc'), unseen.scan('ab\u200bc'));
    assert.deepEqual(Object.getOwnPropertyNames(Object.getPrototypeOf(engine)).sort(), ['constructor', 'scan']);
  }
});

function observeInstances(t, wrap) {
  const Instance = WebAssembly.Instance;
  const calls = [];
  t.mock.method(WebAssembly, 'Instance', function (module, imports) {
    const exports = new Instance(module, imports).exports;
    const log = [];
    calls.push({ module, log });
    const copy = { ...exports };
    for (const [name, value] of Object.entries(exports)) {
      if (typeof value === 'function') {
        copy[name] = (...args) => {
          log.push(name);
          return wrap ? wrap(name, value, args) : value(...args);
        };
      }
    }
    return { exports: copy };
  });
  return calls;
}

test('a different module version is refused before reading its structures', async (t) => {
  const calls = observeInstances(t, (name, fn, args) => {
    const value = fn(...args);
    return name === 'unseen_version' ? value + 1 : value;
  });
  await assert.rejects(load(), { code: 'version' });
  assert.deepEqual(calls[0].log, ['unseen_version']);
});

test('reject oversized inputs before allocating in Wasm', async (t) => {
  const calls = observeInstances(t);
  const engine = await load();
  const limit = 100 << 20;
  const buffer = new ArrayBuffer(limit + 1);
  for (const input of [buffer, 'Ж'.repeat(limit / 2 + 1)]) {
    assert.throws(() => engine.scan(input), { code: 'too_large' });
  }
  assert.ok(!calls[0].log.includes('unseen_alloc'));
  const exact = new Uint8Array(buffer, 0, limit);
  exact[1] = 0x61;
  assert.throws(() => engine.scan(exact), { code: 'malformed', at: { start: 0, end: 1, reason: 'control' } });
});

for (const Fault of [WebAssembly.RuntimeError, RangeError]) {
  test(`${Fault.name} in Wasm retires the instance and the next scan uses the cached module`, async (t) => {
    let failOnce = true;
    const calls = observeInstances(t, (name, fn, args) => {
      if (name === 'unseen_sanitize_text_report' && failOnce) {
        failOnce = false;
        throw new Fault('controlled test fault');
      }
      return fn(...args);
    });
    const engine = await load();
    assert.throws(() => engine.scan('first'), { code: 'internal' });
    assert.equal(calls.length, 1);
    assert.equal(calls[0].log.at(-1), 'unseen_sanitize_text_report');
    assert.equal(engine.scan('second').output, 'second');
    assert.equal(calls.length, 2);
    assert.equal(calls[1].module, calls[0].module);
    assert.equal(calls[1].log[0], 'unseen_version');
    assert.throws(() => engine.scan('a\0'), { code: 'malformed' });
    assert.throws(() => engine.scan(false), { code: 'invalid_argument' });
    assert.equal(engine.scan('third').output, 'third');
    assert.equal(calls.length, 2);
  });
}

test('read failure still frees owned report buffers and argument allocations', async (t) => {
  const calls = observeInstances(t);
  const engine = await load();
  const read = t.mock.method(DataView.prototype, 'getUint32', () => {
    throw Object.assign(new Error('controlled read failure'), { code: 'ERR_HOST' });
  });
  try {
    assert.throws(() => engine.scan('x\u200by'), { code: 'internal' });
  } finally {
    read.mock.restore();
  }
  assert.deepEqual(calls[0].log.slice(-3), ['unseen_report_free', 'unseen_dealloc', 'unseen_dealloc']);
  assert.equal(engine.scan('ok').output, 'ok');
  assert.equal(calls.length, 1);
});
