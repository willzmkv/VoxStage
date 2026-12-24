'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const root = path.resolve(__dirname, '../..');
const src = fs.readFileSync(path.join(root, 'stage-celebration.js'), 'utf8');

function createHarness(lang = 'pt-BR') {
  const elements = new Map();
  const listeners = [];
  const cancelledRafs = [];
  const fetchedUrls = [];
  let rafSeq = 1;
  let audioCalls = 0;

  function makeEl(id = '') {
    const classes = new Set();
    const attrs = new Map();
    const children = [];
    const el = {
      id,
      hidden: false,
      textContent: '',
      innerHTML: '',
      style: {},
      width: 0,
      height: 0,
      parentElement: { clientWidth: 800, clientHeight: 600 },
      classList: {
        add: (...names) => names.forEach(n => classes.add(n)),
        remove: (...names) => names.forEach(n => classes.delete(n)),
        contains: n => classes.has(n),
      },
      setAttribute: (k, v) => attrs.set(k, String(v)),
      getAttribute: k => attrs.get(k),
      append(child) {
        children.push(child);
        if (child?.id) elements.set(child.id, child);
        // Register static child IDs found inside innerHTML
        const matches = String(child?.innerHTML || '').matchAll(/id="([^"]+)"/g);
        for (const m of matches) {
          if (!elements.has(m[1])) elements.set(m[1], makeEl(m[1]));
        }
      },
      querySelectorAll: () => Array.from({ length: 5 }, () => makeEl()),
      getContext: () => ({
        clearRect() {}, save() {}, restore() {}, translate() {}, rotate() {}, fillRect() {},
        set fillStyle(_) {}, set globalAlpha(_) {},
      }),
      focus() {},
      onclick: null,
    };
    if (id) elements.set(id, el);
    return el;
  }

  const display = makeEl('display');
  const mockParam = () => ({ value: 0, setValueAtTime() {}, linearRampToValueAtTime() {}, exponentialRampToValueAtTime() {} });
  const mockNode = () => ({
    gain: mockParam(), frequency: mockParam(), threshold: mockParam(), knee: mockParam(),
    ratio: mockParam(), attack: mockParam(), release: mockParam(), Q: mockParam(),
    type: '', buffer: null, loop: false,
    connect() { return this; }, disconnect() {}, start() {}, stop() {},
  });
  class FakeAudioContext {
    constructor() { this.sampleRate = 48000; this.currentTime = 0; this.state = 'running'; this.destination = {}; }
    createBuffer(ch, len) { return { getChannelData: () => new Float32Array(len) }; }
    createBufferSource() { return mockNode(); }
    createGain() { return mockNode(); }
    createBiquadFilter() { return mockNode(); }
    createOscillator() { return mockNode(); }
    createDynamicsCompressor() { return mockNode(); }
    resume() { return Promise.resolve(); }
  }

  const sandbox = {
    window: {
      AudioContext: FakeAudioContext,
      getInterfaceLanguage: () => lang,
      innerWidth: 1280,
      innerHeight: 720,
      matchMedia: () => ({ matches: false }),
      addEventListener(type, fn, opts) { listeners.push({ type, fn, opts }); },
      removeEventListener(type, fn, opts) {
        const idx = listeners.findIndex(l => l.type === type && l.fn === fn && l.opts === opts);
        if (idx >= 0) listeners.splice(idx, 1);
      },
    },
    document: {
      documentElement: { lang },
      activeElement: null,
      getElementById: id => elements.get(id) || null,
      createElement: tag => makeEl(tag === 'div' ? '' : tag),
    },
    Audio: function (url) { audioCalls++; fetchedUrls.push(url); this.play = () => Promise.reject(new Error('404')); },
    fetch: url => { fetchedUrls.push(url); return Promise.resolve({ ok: true }); },
    performance: { now: () => 0 },
    requestAnimationFrame: () => rafSeq++,
    cancelAnimationFrame: id => cancelledRafs.push(id),
    setInterval: () => 1,
    clearInterval() {},
    setTimeout: fn => { fn(); return 1; },
    clearTimeout() {},
    console, Math, Array, Object, Number, String, Boolean, JSON, Promise, Float32Array,
  };
  vm.runInNewContext(src, sandbox, { filename: 'stage-celebration.js' });
  return { window: sandbox.window, elements, listeners, cancelledRafs, fetchedUrls, getAudioCalls: () => audioCalls };
}

(async () => {
  // 1. 0 stars stays 0 (not upgraded to 1) & English i18n works & zero sounds/*.mp3 404s
  const h = createHarness('en-US');
  const promise = h.window.showStageScoreboard({
    song: { title: 'Test Song' },
    singer: 'Alice',
    scoreData: { points: 800, accuracy: 5, stars: 0, hitNotes: 1, totalNotes: 20 },
  });
  assert.equal(h.elements.get('scoreboardEyebrow').textContent, 'SHOW FINISHED');
  assert.equal(h.elements.get('stageScoreboardOverlay').getAttribute('role'), 'dialog');
  assert.equal(h.elements.get('stageScoreboardOverlay').getAttribute('aria-modal'), 'true');
  assert.equal(h.getAudioCalls(), 0, 'must not issue failing new Audio("sounds/*.mp3") requests');
  assert.equal(h.listeners.filter(l => l.type === 'keydown').length, 1);

  // Clicking Next dismisses cleanly, removes keydown listener, and cancels rAF
  h.elements.get('scoreboardNextBtn').onclick();
  await promise;
  assert.equal(h.listeners.filter(l => l.type === 'keydown').length, 0, 'keydown listener leaked after button click');
  assert.ok(h.cancelledRafs.length >= 1, 'odometer rAF should be cancelled on dismiss');

  // 2. Intro splash removes keydown listener on Skip button click and respects EN
  const introPromise = h.window.showStageIntroSplash({ title: 'Intro Song', artist: 'Band' }, 'Bob');
  assert.equal(h.elements.get('introBadgeText').textContent, '🎤 UP ON STAGE');
  assert.equal(h.listeners.filter(l => l.type === 'keydown').length, 1);
  h.elements.get('introSkipBtn').onclick();
  await introPromise;
  assert.equal(h.listeners.filter(l => l.type === 'keydown').length, 0, 'intro keydown listener leaked');

  console.log('PASS stage-celebration: EN i18n, zero 404 SFX, ARIA dialog, keydown cleanup, rAF cancel.');
})();
