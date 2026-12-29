// node --test crates/islands/src/mac/viewer_refresh.test.mjs
// Run the actual injected scripts without WebKit, a window or a user's files.
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';
import { test } from 'node:test';
import assert from 'node:assert/strict';

const source = readFileSync(new URL('viewer.rs', import.meta.url), 'utf8');
const script = name => source.split('const '+name+': &str = r#"')[1].split('"#;')[0];

test('generic Refresh shares one dispatch per page and ignores stale callbacks after reload', async () => {
    const messages = [], timers = new Set();
    function load() {
        const window = new EventTarget();
        window.webkit = {messageHandlers:{heimdall:{postMessage: raw => messages.push(JSON.parse(raw))}}};
        runInNewContext(script('BRIDGE_SCRIPT'), {
            document:new EventTarget(), window, Event, CustomEvent,
            setTimeout(fn) { timers.add(fn); return fn; }, clearTimeout(fn) { timers.delete(fn); }
        });
        return window;
    }
    const first = load();
    const a = first.heimdall.send('Refresh'), b = first.heimdall.send('Refresh');
    assert.equal((await first.heimdall.send('refresh')).status, 'busy');
    assert.equal(messages.length,1);
    const old = messages[0].id;
    first.__heimdallReceipt(old,'queued');
    assert.deepEqual((await Promise.all([a,b])).map(r => r.status),['queued','queued']);
    first.heimdall.send('REFRESH');
    assert.equal(messages.length,1);
    first.__heimdallReceipt(old,'done');
    first.heimdall.send('refresh');
    assert.equal(messages.length,2);

    timers.clear(); // The previous document was destroyed.
    const next = load();
    const pair = [next.heimdall.send('refresh'),next.heimdall.send('refresh')];
    assert.equal(messages.length,3);
    next.__heimdallReceipt(messages[1].id,'failed');
    next.__heimdallReceipt(messages[2].id,'done');
    assert.deepEqual((await Promise.all(pair)).map(r => r.status),['done','done']);
    for (const status of ['failed','refused']) {
        const retry = next.heimdall.send('refresh');
        next.__heimdallReceipt(messages.at(-1).id,status);
        assert.equal((await retry).status,status);
    }
    assert.equal(messages.length,5);
    const lost = next.heimdall.send('Refresh');
    assert.equal(timers.size,1);
    timers.values().next().value();
    assert.equal((await lost).status,'unknown');
    const retry = next.heimdall.send('refresh');
    next.__heimdallReceipt(messages[5].id,'failed');
    next.__heimdallReceipt(messages[6].id,'done');
    assert.equal((await retry).status,'done');
    assert.equal(timers.size,0);
});

test('applications.refresh waits for its own receipt, retries loss and ignores stale replies', async () => {
    const ready = [], messages = [], timers = new Map(), events = [];
    const label = {textContent:'Refresh'};
    const classes = new Set();
    const button = {
        classList: {contains: c => classes.has(c), add: c => classes.add(c)},
        querySelector: s => s === 'span' ? label : null,
        addEventListener(type, cb) { assert.equal(type, 'click'); this.click = cb; }
    };
    const document = {
        readyState: 'loading', dispatchEvent() {},
        querySelector: s => s === '[data-act="applications.refresh"]' ? button : null,
        addEventListener(type, cb) { assert.equal(type, 'DOMContentLoaded'); ready.push(cb); }
    };
    const window = {
        dispatchEvent(e) { if (e.detail) events.push(e.detail.status); },
        webkit: {messageHandlers: {heimdall: {postMessage: raw => messages.push(JSON.parse(raw))}}}
    };
    runInNewContext(script('BRIDGE_SCRIPT') + script('TRACKER_SCRIPT'), {
        document, window, Event, CustomEvent, queueMicrotask,
        setTimeout(cb) { timers.set(cb, cb); return cb; }, clearTimeout: id => timers.delete(id)
    });
    for (const cb of ready) cb();
    assert.ok(classes.has('on'));
    const click = async () => { button.click({preventDefault(){}, stopPropagation(){}}); await Promise.resolve(); };
    const check = (text, disabled) => assert.deepEqual([label.textContent, button.disabled], [text, disabled]);
    await click();
    check('Sending…', true);
    assert.equal(messages[0].action, 'applications.refresh');
    await click();
    assert.equal(messages.length, 1);
    timers.values().next().value();
    await Promise.resolve();
    check('Retry', false);
    await click();
    window.__heimdallReceipt(messages[0].id, 'done');
    await Promise.resolve();
    check('Sending…', true);
    for (const [status, text] of [['queued','Queued'],['accepted','Checking…'],['done','Checked']]) {
        window.__heimdallReceipt(messages[1].id, status);
        await Promise.resolve();
        check(text, status !== 'done');
    }
    await click();
    window.__heimdallReceipt(messages[2].id, 'failed');
    await Promise.resolve();
    check('Retry', false);
    assert.deepEqual(events, ['unknown','queued','accepted','done','failed']);
    await click();
    window.__heimdallReceipt(messages[3].id, 'unresolved');
    await Promise.resolve();
    check('Outcome unknown', true);
    await click();
    assert.equal(messages.length, 4);
    window.__heimdallReceipt(messages[3].id, 'done');
    await Promise.resolve();
    check('Checked', false);
    assert.equal(timers.size, 0);
});

test('refresh_logs then refresh_full returns busy until the first receipt closes', async () => {
    const messages = [], events = [], timers = new Set();
    const window = new EventTarget();
    window.addEventListener('heimdall-receipt', e => events.push(e.detail.status));
    window.webkit = {messageHandlers:{heimdall:{postMessage: raw => messages.push(JSON.parse(raw))}}};
    runInNewContext(script('BRIDGE_SCRIPT'), {
        document: new EventTarget(), window, Event, CustomEvent,
        setTimeout(fn) { timers.add(fn); return fn; }, clearTimeout(fn) { timers.delete(fn); }
    });
    const first = window.heimdall.send('v13.refresh_logs', {run_id: 'v13'}, 'Pull logs');
    const dup = window.heimdall.send('v13.refresh_logs');
    assert.equal((await window.heimdall.send('V13.refresh_logs')).status, 'busy');
    const other = await window.heimdall.send('v13.refresh_full');
    assert.equal(other.status, 'busy');
    assert.notEqual(other.id, messages[0].id);
    assert.equal(messages.length, 1);
    assert.equal(messages[0].action, 'v13.refresh_logs');
    window.__heimdallReceipt(messages[0].id, 'queued');
    window.__heimdallReceipt(messages[0].id, 'accepted');
    window.__heimdallReceipt(messages[0].id, 'done');
    assert.deepEqual((await Promise.all([first, dup])).map(r => r.status), ['queued', 'queued']);
    assert.deepEqual(events, ['busy', 'busy', 'queued', 'accepted', 'done']);
    // After terminal done, a new refresh click dispatches cleanly.
    const next = window.heimdall.send('v13.refresh_full');
    assert.equal(messages[1].action, 'v13.refresh_full');
    assert.equal(messages.length, 2);
    window.__heimdallReceipt(messages[1].id, 'done');
    assert.equal((await next).status, 'done');
    // Non-refresh actions are unaffected by refresh dedup.
    const pick = window.heimdall.send('keep', 'a', 'Keep');
    assert.equal(messages.length, 3);
    window.__heimdallReceipt(messages[2].id, 'queued');
    assert.equal((await pick).status, 'queued');
    assert.equal(timers.size, 0);
});
