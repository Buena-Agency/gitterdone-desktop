import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import vm from 'node:vm';

const main = await readFile(new URL('../src-tauri/scripts/main-bridge.js', import.meta.url), 'utf8');
const pill = await readFile(new URL('../src-tauri/scripts/pill-bridge.js', import.meta.url), 'utf8');
const flush = () => new Promise(resolve => setImmediate(resolve));

function harness(source = main, invoke = () => Promise.resolve(), platform = 'Win32', notifications = '') {
  const events = new Map();
  const calls = [];
  const opened = [];
  const dispatched = [];
  const page = { takes: false };
  let chrome = null;
  let mutation;
  class Element {
    constructor(tag) { this.tag = tag; this.children = []; this.listeners = new Map(); this.style = {}; }
    append(...nodes) { for (const node of nodes) { node.parent = this; this.children.push(node); } }
    appendChild(node) { this.append(node); }
    addEventListener(name, callback) { this.listeners.set(name, callback); }
    setAttribute() {}
    remove() { this.parent.children = this.parent.children.filter(child => child !== this); }
    click() { this.listeners.get('click')?.(); }
  }
  const body = new Element('body');
  const all = node => [node, ...node.children.flatMap(all)];
  const document = {
    body, documentElement: {}, readyState: 'complete',
    querySelector: () => chrome,
    getElementById: id => all(body).find(node => node.id === id),
    createElement: tag => new Element(tag),
  };
  const window = {
    __GD_SHELL_VERSION__: '1.2.3',
    __GD_NOTIFICATIONS__: notifications,
    __TAURI__: {
      core: { invoke: (name, args) => { calls.push({ name, args }); return invoke(name, args); } },
      event: { listen: (name, callback) => { events.set(name, callback); return Promise.resolve(() => {}); } },
    },
    addEventListener: (name, callback) => events.set(name, callback),
    location: { assign: url => opened.push(url) },
    dispatchEvent: event => { dispatched.push(event); return !page.takes; },
  };
  vm.runInNewContext(source, {
    window, document, navigator: { platform, userAgent: 'test' },
    MutationObserver: class { constructor(callback) { mutation = callback; } observe() {} disconnect() {} },
    requestAnimationFrame: callback => callback(),
    Promise, Error, CustomEvent: class { constructor(type, init) { Object.assign(this, { type }, init); } },
  });
  return { opened, dispatched, page, calls, window, events, body, document, ready: () => { chrome = {}; mutation(); } };
}

test('bridge advertises the version and readiness only once after real UI appears', async () => {
  const h = harness();
  assert.equal(h.window.gdVersion, '1.2.3');
  assert.equal(h.calls.length, 0);
  h.ready(); h.ready();
  assert.equal(h.calls.filter(call => call.name === 'gd_app_ready').length, 1);
  h.window.gdFocusStarted('fake-task');
  assert.equal(h.calls.at(-1).name, 'gd_focus_started');
  assert.equal(h.calls.at(-1).args.taskId, 'fake-task');
  await flush();
});

test('passkeys are advertised only when the shell says this build can use them', () => {
  assert.equal(harness(main, undefined, 'MacIntel').window.gdPasskeys, undefined);
  assert.equal(harness('window.__GD_PASSKEYS__=false;' + main, undefined, 'MacIntel').window.gdPasskeys, undefined);
  assert.equal(harness('window.__GD_PASSKEYS__=true;' + main, undefined, 'MacIntel').window.gdPasskeys, true);
});

test('screen recording is advertised on Windows only', () => {
  assert.equal(harness().window.gdCanRecord, true);
  for (const platform of ['MacIntel', 'Linux x86_64', '']) {
    const h = harness(main, undefined, platform);
    assert.equal(h.window.gdDesktop, true);
    assert.equal(h.window.gdCanRecord, undefined, platform);
  }
  assert.equal(harness(pill).window.gdCanRecord, undefined);
});

test('update notification is deduplicated and never installs without a click', () => {
  const h = harness();
  h.events.get('gd-update-ready')(); h.events.get('gd-update-ready')();
  assert.equal(h.body.children.length, 1);
  assert.equal(h.calls.length, 0);
  assert.match(h.body.children[0].children[0].textContent, /available/);
  assert.doesNotMatch(h.body.children[0].children[0].textContent, /downloaded|ready/);
});

test('double update click is single-flight; failed install stays visible and permits explicit retry', async () => {
  let reject;
  const h = harness(main, () => new Promise((_, no) => { reject = no; }));
  h.events.get('gd-update-ready')();
  const toast = h.body.children[0];
  const [message, button, dismiss] = toast.children;
  button.click(); button.click(); dismiss.click();
  await flush();
  assert.equal(h.calls.length, 1);
  assert.equal(h.calls[0].name, 'gd_quit_and_install');
  assert.equal(h.body.children[0], toast);
  assert.equal(button.disabled, true);
  reject(new Error('private provider diagnostic'));
  await flush();
  assert.equal(button.disabled, false);
  assert.equal(dismiss.disabled, false);
  assert.match(message.textContent, /could not be installed/);
  assert.doesNotMatch(message.textContent, /private provider/);
  button.click(); await flush();
  assert.equal(h.calls.length, 2);
});

test('successful apply acknowledgement keeps controls locked while native restart finishes', async () => {
  const h = harness(); h.events.get('gd-update-ready')();
  const button = h.body.children[0].children[1];
  button.click(); await flush(); button.click(); await flush();
  assert.equal(h.calls.length, 1);
  assert.equal(button.disabled, true);
  assert.equal(button.textContent, 'Restarting…');
});

test('synchronous invocation failure is contained and does not hide the update action', async () => {
  const h = harness(main, () => { throw new Error('blocked'); });
  h.events.get('gd-update-ready')();
  const button = h.body.children[0].children[1];
  button.click(); await flush();
  assert.equal(button.disabled, false);
  assert.equal(h.body.children.length, 1);
});

test('fire-and-forget main and pill calls contain native ACL rejection', async () => {
  const fail = () => Promise.reject(new Error('denied'));
  const mainBridge = harness(main, fail);
  mainBridge.window.gdAppReady(); mainBridge.window.gdLog('test'); mainBridge.window.gdFocusStarted('test');
  const pillBridge = harness(pill, fail);
  pillBridge.window.gdOpenTask('fake'); pillBridge.window.gdResizePill(400, 56);
  pillBridge.window.gdMovePill(2, 3); pillBridge.window.gdSetAnim(200, 'out'); pillBridge.window.gdLog('test');
  await flush();
  assert.equal(mainBridge.calls.length, 3);
  assert.deepEqual(pillBridge.calls.map(call => call.name), [
    'gd_open_task', 'gd_resize_pill', 'gd_move_pill', 'gd_set_anim', 'gd_log',
  ]);
});

test('quick task shortcuts go to the shell as a bounded list; the one-shortcut form fills the first slot', async () => {
  const h = harness();
  h.window.gdSetQuickTaskShortcuts(['Alt+N', 'CommandOrControl+Shift+Space', 'Alt+Q']);
  h.window.gdSetQuickTaskShortcuts('nope');
  h.window.gdSetQuickTaskShortcuts(['Alt+N', 5]);
  h.window.gdSetQuickTaskShortcut('Alt+M');
  h.window.gdSetQuickTaskShortcut('');
  await flush();
  assert.deepEqual(h.calls.filter(call => call.name === 'gd_set_quick_task_shortcuts').map(call => [...call.args.accelerators]), [
    ['Alt+N', 'CommandOrControl+Shift+Space'], [], ['Alt+N', ''], ['Alt+M'], [''],
  ]);
  assert.equal(harness(pill).window.gdSetQuickTaskShortcuts, undefined);
});

test('unread badge sends only changes, as a bounded whole number', async () => {
  const h = harness();
  h.window.gdSetBadge(3); h.window.gdSetBadge(3); h.window.gdSetBadge('4');
  h.window.gdSetBadge(-2); h.window.gdSetBadge(NaN); h.window.gdSetBadge(1e9); h.window.gdSetBadge(2.7);
  await flush();
  assert.deepEqual(h.calls.filter(call => call.name === 'gd_set_badge').map(call => call.args.count), [3, 4, 0, 9999, 2]);
});

test('only macOS replaces the page notifications', () => {
  assert.equal(harness().window.Notification, undefined);
  assert.equal(typeof harness(main, undefined, 'MacIntel', 'default').window.Notification, 'function');
});

test('macOS notifications ask, show, click and close through the shell', async () => {
  const answers = { gd_request_notifications: 'granted', gd_notification_permission: 'default' };
  const h = harness(main, name => Promise.resolve(answers[name]), 'MacIntel', 'default');
  const { Notification } = h.window;
  await flush();
  assert.equal(Notification.permission, 'default');
  assert.equal(await Notification.requestPermission(), 'granted');
  assert.equal(Notification.permission, 'granted');

  const n = new Notification('News', { body: 'Hello', tag: 'id-1' });
  let clicks = 0;
  n.onclick = event => { event.preventDefault(); clicks += 1; n.close(); };
  await flush();
  const shown = h.calls.find(call => call.name === 'gd_notify').args;
  assert.deepEqual([shown.tag, shown.title, shown.body], ['id-1', 'News', 'Hello']);
  const click = tag => h.events.get('gd-notification-click')({ payload: tag });
  click('another'); assert.equal(clicks, 0);
  click('id-1'); click('id-1'); assert.equal(clicks, 1);
  assert.equal(h.calls.filter(call => call.name === 'gd_close_notification').length, 1);
});

test('macOS notifications report a refusal and follow System Settings', async () => {
  const h = harness(main, name => name === 'gd_notify' ? Promise.reject(new Error('no')) : Promise.resolve('denied'), 'MacIntel', 'granted');
  const n = new h.window.Notification('News');
  let errors = 0; n.onerror = () => { errors += 1; };
  await flush(); await flush();
  assert.equal(errors, 1);
  assert.equal(h.window.Notification.permission, 'denied');
});

test('only macOS offers Apple push, and asks the shell for the token', async () => {
  assert.equal(harness().window.gdPush, undefined);
  const device = { token: 'ab', environment: 'production' };
  const h = harness(main, name => Promise.resolve(name === 'gd_push_register' ? device : null), 'MacIntel', 'granted');
  assert.equal(await h.window.gdPush.register(), device);
  await h.window.gdPush.unregister();
  assert.ok(h.calls.some(call => call.name === 'gd_push_unregister'));
  assert.deepEqual(h.opened, []);
});

test('a clicked push opens its task in the running page, or loads it', async () => {
  let next = null;
  const h = harness(main, name => { const to = name === 'gd_push_take_open' ? next : null; if (to) next = null; return Promise.resolve(to); }, 'MacIntel', 'granted');
  const click = async to => { next = to; h.events.get('gd-push-open')(); await flush(); };
  await flush();
  h.page.takes = true;
  await click({ task: 't1', workspace: '', link: null });
  assert.equal(h.dispatched[0].type, 'gitterdone:push-open');
  assert.deepEqual({ ...h.dispatched[0].detail }, { task: 't1', workspace: '' });
  assert.deepEqual(h.opened, []);
  await click({ task: null, workspace: null, link: '/schedule' });
  h.page.takes = false;
  await click({ task: 't2', workspace: 'w', link: null });
  assert.deepEqual(h.opened, ['/schedule', '/?task=t2&workspace=w']);
});

test('a push that started the app is opened when the page loads', async () => {
  const h = harness(main, name => Promise.resolve(name === 'gd_push_take_open' ? { task: 't1', workspace: 'w', link: null } : null), 'MacIntel', 'granted');
  await flush();
  assert.deepEqual(h.opened, ['/?task=t1&workspace=w']);
  assert.deepEqual(h.dispatched, []);
});
