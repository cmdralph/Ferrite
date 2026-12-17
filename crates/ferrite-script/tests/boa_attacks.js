// For no_builtin_panics in boa_patches.rs: every function of the standard
// library, and arguments that change the receiver when they are looked at.

const buffer = () => {
  const b = new ArrayBuffer(16, { maxByteLength: 32 });
  new Uint8Array(b).set([1, 2, 3, 4, 5, 6, 7, 8]);
  return b;
};

// Receivers by the name of their prototype: how to make one, and how page
// code can change its contents.
const receivers = {
  'Object.prototype': [() => ({ a: 1, get b() { return 2; } }), o => { delete o.a; }],
  'Function.prototype': [() => function f(a, b) { return a; }, f => { delete f.length; }],
  'Array.prototype': [() => [3, 1, 2, [4], 5], a => { a.length = 0; }, a => { a.push(1, 2, 3); }],
  'String.prototype': [() => new String('a-b-c'), s => { s.y = 1; }],
  'Number.prototype': [() => new Number(12.5), n => { n.y = 1; }],
  'Boolean.prototype': [() => new Boolean(true), n => { n.y = 1; }],
  'Symbol.prototype': [() => Object(Symbol('s')), n => { n.y = 1; }],
  'BigInt.prototype': [() => Object(12n), n => { n.y = 1; }],
  'RegExp.prototype': [() => /(b)|c/dg, r => { r.compile('(?<x>a)', 'y'); }, r => { r.lastIndex = 9; }],
  'Date.prototype': [() => new Date(1e12), d => { d.setTime(NaN); }],
  'Map.prototype': [() => new Map([[1, 2], [3, 4]]), m => { m.clear(); }, m => { for (let i = 0; i < 9; i++) m.set({}, i); }],
  'Set.prototype': [() => new Set([1, 2, 3]), s => { s.clear(); }, s => { for (let i = 0; i < 9; i++) s.add({}); }],
  'WeakMap.prototype': [() => new WeakMap([[receivers, 1]]), m => { m.delete(receivers); m.set({}, 1); }],
  'WeakSet.prototype': [() => new WeakSet([receivers]), s => { s.delete(receivers); s.add({}); }],
  'WeakRef.prototype': [() => new WeakRef(receivers), r => { r.deref(); }],
  'FinalizationRegistry.prototype': [() => new FinalizationRegistry(() => {}), r => { r.register({}, 1, r); r.unregister(r); }],
  'Promise.prototype': [() => Promise.resolve(1), p => { p.then(() => {}); }],
  'Error.prototype': [() => new Error('e', { cause: 1 }), e => { delete e.stack; e.message = {}; }],
  'ArrayBuffer.prototype': [buffer, b => { b.resize(0); }, b => { b.resize(32); }],
  'SharedArrayBuffer.prototype': [() => new SharedArrayBuffer(8, { maxByteLength: 32 }), b => { b.grow(32); }],
  'DataView.prototype': [() => new DataView(buffer(), 2), v => { v.buffer.resize(0); }, v => { v.buffer.resize(32); }, v => { v.setInt8(0, 1); }],
  'Generator': [() => (function* () { try { yield 1; } finally { yield 2; } })(), g => { g.next(); }, g => { g.return(); }],
  'AsyncGenerator': [() => (async function* () { try { yield 1; } finally { yield 2; } })(), g => { g.next(); }, g => { g.return(); }],
  'ArrayIterator': [() => [1, 2, 3].values(), i => { i.next(); }],
  'TypedArrayIterator': [() => new Uint8Array(buffer()).entries(), i => { i.next(); }],
  'MapIterator': [() => new Map([[1, 2], [3, 4]]).entries(), i => { i.next(); }],
  'SetIterator': [() => new Set([1, 2]).entries(), i => { i.next(); }],
  'StringIterator': [() => 'abc'[Symbol.iterator](), i => { i.next(); }],
  'RegExpStringIterator': [() => 'abab'.matchAll(/a/g), i => { i.next(); }],
  'Iterator.prototype': [() => [1, 2, 3].values(), i => { i.next(); }],
  'IteratorHelper': [() => [1, 2, 3].values().flatMap(x => [x, x]), i => { i.next(); }, i => { i.return(); }],
  'WrapForValidIterator': [() => Iterator.from({ next() { return { done: false }; } }), i => { i.next(); }],
  'AsyncFromSyncIterator': [() => [1, 2].values(), i => { i.next(); }],
  'Temporal.Instant.prototype': [() => Temporal.Instant.from('2020-01-02T03:04:05Z')],
  'Temporal.PlainDate.prototype': [() => Temporal.PlainDate.from('2020-01-02')],
  'Temporal.PlainTime.prototype': [() => Temporal.PlainTime.from('03:04:05')],
  'Temporal.PlainDateTime.prototype': [() => Temporal.PlainDateTime.from('2020-01-02T03:04:05')],
  'Temporal.PlainYearMonth.prototype': [() => Temporal.PlainYearMonth.from('2020-01')],
  'Temporal.PlainMonthDay.prototype': [() => Temporal.PlainMonthDay.from('01-02')],
  'Temporal.ZonedDateTime.prototype': [() => Temporal.ZonedDateTime.from('2020-01-02T03:04:05[UTC]')],
  'Temporal.Duration.prototype': [() => Temporal.Duration.from('P1DT2H')],
};
for (const A of [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint32Array, Float32Array, Float64Array, BigInt64Array])
  receivers[A.name + '.prototype'] = [() => new A(buffer(), 0), a => { a.buffer.resize(0); }, a => { a.buffer.resize(32); }];

const anyReceiver = [() => ({ a: 1, length: 3, 0: 1, 1: 2, 2: 3 }), o => { o.length = 0; }];

// Every function, with the receivers to call it on.
const functions = [];
{
  const seen = new Set();
  const own = (path, object, to) => {
    for (const key of Reflect.ownKeys(object)) {
      const desc = Reflect.getOwnPropertyDescriptor(object, key);
      const name = path + '.' + String(key);
      for (const [kind, f] of [['', desc.value], ['get ', desc.get], ['set ', desc.set]]) {
        if (typeof f !== 'function') {
          if (f && typeof f === 'object' && key !== 'prototype') walk(name, f);
          continue;
        }
        // Waiting is not a panic, and the harness needs its own globals.
        if (/^Atomics\.wait/.test(name)) continue;
        if (!seen.has(f) || path.endsWith('Array.prototype')) functions.push({ name: kind + name, f, to });
        walk(name, f);
      }
    }
  };
  const walk = (path, value) => {
    if (seen.has(value)) return;
    seen.add(value);
    own(path, value, [receivers[path], path.endsWith('.prototype') ? undefined : [() => value, v => { v.y = 1; delete v.y; }], anyReceiver].filter(Boolean));
    if (typeof value === 'function' && value.prototype && typeof value.prototype === 'object')
      walk(path + '.prototype', value.prototype);
  };
  // Prototypes that only their objects lead to.
  for (const name of Object.keys(receivers)) {
    const object = receivers[name][0]();
    for (let p = Object.getPrototypeOf(object); p && p !== Object.prototype; p = Object.getPrototypeOf(p)) {
      if (seen.has(p) && !name.includes('Array.')) continue;
      seen.add(p);
      own(name, p, [receivers[name]]);
    }
  }
  for (const key of Reflect.ownKeys(globalThis)) {
    const value = globalThis[key];
    if (value === globalThis || value === receivers || value === functions) continue;
    if (value && (typeof value === 'object' || typeof value === 'function')) {
      if (typeof value === 'function' && /^[a-z]/.test(String(key)) && !String(value).includes('[native code]')) continue;
      walk(String(key), value);
      if (typeof value === 'function') functions.push({ name: String(key), f: value, to: [anyReceiver] });
    }
  }
}

// What a property of a hostile argument is, after the change.
const primitives = [0, 1, 2, '2020-01-02T03:04:05Z[UTC]', '2020-01-02', 'P1D', 'day', 'a', 1n, undefined];

// An argument that calls `change` whenever it is looked at.
function hostile(change, primitive) {
  const convert = () => { change(); return primitive; };
  const fields = { year: 2020, month: 1, monthCode: 'M01', day: 2, hour: 3, days: 1, hours: 1, length: 2, size: 2, 0: 1, 1: 2, smallestUnit: 'hour', largestUnit: 'hour', direction: 'next', timeZone: 'UTC', value: 1, done: false };
  return new Proxy(function () { change(); return primitive; }, {
    get(_, key) {
      change();
      if (key === Symbol.toPrimitive || key === 'valueOf' || key === 'toString') return convert;
      if (key === 'calendar' || key === Symbol.species || key === 'constructor') return undefined;
      if (key === 'exec' || key === 'next' || key === 'has' || key === 'keys' || key === 'return' || key === 'then' || key === 'toJSON') return hostile(change, primitive);
      return fields[key];
    },
    has() { change(); return true; },
    ownKeys() { change(); return ['length', 'name', 'prototype', 'x']; },
    getOwnPropertyDescriptor(t, key) { change(); return Reflect.getOwnPropertyDescriptor(t, key); },
    getPrototypeOf() { change(); return Function.prototype; },
  });
}

const { apply, construct, getPrototypeOf, setPrototypeOf } = Reflect;
let round = 0;

function attack(index) {
  const { f, to } = functions[index];
  for (const [make, ...contents] of to) {
    const changes = [
      o => { o.x = 1; },
      o => { delete o.x; Object.defineProperty(o, 'z', { value: 1, configurable: true }); Object.setPrototypeOf(o, null); },
      ...contents,
    ];
    for (const change of changes) for (const primitive of primitives) {
      const own = make();
      const harmless = [() => own, () => make(), () => 1, () => '2020-01-02T03:04:05Z[UTC]', () => x => x, () => ({})];
      const lists = [h => [h], h => [h, h], h => [h, h, h], ...harmless.flatMap(m => [h => [m(), h], h => [m(), h, h], h => [m(), m(), h]])];
      for (const list of lists) {
        const receiver = make();
        let times = 0;
        const h = hostile(() => {
          // Endless work is not a panic.
          if (++times > 200) throw 'enough';
          for (const changed of [receiver, own]) try { change(changed); } catch {}
        }, primitive);
        // What a function reads of its receiver, and the result it has the receiver make.
        const proto = getPrototypeOf(receiver), shared = receiver === own;
        if (!shared && ++round % 2) try {
          if (Array.isArray(receiver)) receiver.push(h);
          if (receiver instanceof RegExp) receiver.lastIndex = h;
          const { constructor } = receiver;
          if (typeof constructor === 'function')
            receiver.constructor = { [Symbol.species]: function (...args) { h(); return construct(constructor, args); } };
        } catch {}
        let result;
        try { result = apply(f, receiver, list(h)); } catch {}
        try { if (result && typeof result.next === 'function') { result.next(h); result.return(h); } } catch {}
        try { construct(f, list(h)); } catch {}
        // The next attacks need the globals as they were.
        if (shared) setPrototypeOf(receiver, proto);
      }
    }
  }
}
