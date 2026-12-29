import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { createHash } from 'node:crypto';
import { profileProblem } from '../scripts/check-provisioning-profile.mjs';
const read = path => readFile(new URL('../' + path, import.meta.url), 'utf8');

test('Windows has an NSIS installer and macOS keeps app plus DMG', async () => {
  const windows = JSON.parse(await read('src-tauri/tauri.windows.conf.json'));
  const mac = JSON.parse(await read('src-tauri/tauri.macos.conf.json'));
  assert.deepEqual(windows.bundle.targets, ['nsis']);
  assert.deepEqual(mac.bundle.targets, ['app', 'dmg']);
});

test('the Mac app has its own id, and Windows keeps the one its sign-in is stored under', async () => {
  assert.equal(JSON.parse(await read('src-tauri/tauri.macos.conf.json')).identifier, 'org.gitterdone.desktop');
  assert.equal(JSON.parse(await read('src-tauri/tauri.conf.json')).identifier, 'pro.gitterdone.desktop');
  assert.equal(JSON.parse(await read('src-tauri/tauri.windows.conf.json')).identifier, undefined);
});

test('macOS declares why it wants the microphone and may open it under the hardened runtime', async () => {
  const { macOS } = JSON.parse(await read('src-tauri/tauri.conf.json')).bundle;
  assert.equal(macOS.hardenedRuntime, true);
  assert.equal(macOS.entitlements, 'Entitlements.plist');
  const entitlements = await read('src-tauri/Entitlements.plist');
  assert.deepEqual([...entitlements.matchAll(/<key>([^<]+)<\/key>/g)].map(match => match[1]),
    ['com.apple.security.device.audio-input']);
  assert.match(entitlements, /audio-input<\/key>\s*<true\/>/);
  // Tauri merges src-tauri/Info.plist into the bundle by its file name.
  const info = await read('src-tauri/Info.plist');
  assert.match(info, /<key>NSMicrophoneUsageDescription<\/key>\s*<string>[^<]+<\/string>/);
  assert.doesNotMatch(info, /NSCameraUsageDescription/);
});

test('direct cargo checks use features matching the configured transparent macOS windows', async () => {
  const config = JSON.parse(await read('src-tauri/tauri.conf.json'));
  const cargo = await read('src-tauri/Cargo.toml');
  assert.equal(config.app.macOSPrivateApi, true);
  assert.match(cargo, /^tauri = .*features = \["macos-private-api"\]/m);
});

test('PR checks are read-only, do not sign/publish, and execute functional plus Rust tests', async () => {
  const check = await read('.github/workflows/check.yml');
  assert.match(check, /contents: read/);
  assert.doesNotMatch(check, /secrets\.|tauri-action|signing|gh release|workflow_run|pull_request_target/);
  assert.match(check, /run: npm test/);
  assert.match(check, /cargo check --locked/);
  assert.match(check, /cargo clippy --locked -- -D warnings/);
  assert.match(check, /cargo test --locked --lib/);
});

test('push and passkeys are asked for only in builds that carry a checked profile', async () => {
  const keys = async path => [...(await read(path)).matchAll(/<key>([^<]+)<\/key>/g)].map(match => match[1]);
  const push = JSON.parse(await read('src-tauri/tauri.push.conf.json')).bundle.macOS;
  assert.equal(push.entitlements, 'Entitlements.push.plist');
  assert.deepEqual(push.files, { 'embedded.provisionprofile': 'embedded.provisionprofile' });
  // Everything the ordinary build may do, plus push and the two ids that go with it.
  assert.deepEqual(await keys('src-tauri/Entitlements.push.plist'), [...await keys('src-tauri/Entitlements.plist'),
    'com.apple.application-identifier', 'com.apple.developer.team-identifier', 'com.apple.developer.aps-environment', 'com.apple.developer.associated-domains']);
  assert.match(await read('src-tauri/Entitlements.push.plist'), /<string>webcredentials:app\.gitterdone\.org<\/string>/);
  const { identifier } = JSON.parse(await read('src-tauri/tauri.macos.conf.json'));
  assert.match(await read('src-tauri/Entitlements.push.plist'), new RegExp(`<string>87P39MB3U6\\.${identifier}</string>`));
  const build = await read('.github/workflows/build.yml');
  assert.ok(build.indexOf('check-provisioning-profile.mjs') < build.indexOf('tauri.push.conf.json'));
});

test('a profile that would stop the app from opening is refused', () => {
  const certificate = Buffer.from('synthetic certificate');
  const sha1 = createHash('sha1').update(certificate).digest('hex');
  const profile = (over = {}) => {
    const v = { app: '87P39MB3U6.org.gitterdone.desktop', aps: 'production', all: '<true/>', expires: '2044-01-01T00:00:00Z', domains: '<key>com.apple.developer.associated-domains</key> <string>*</string>', ...over };
    return `<key>DeveloperCertificates</key> <array> <data>${certificate.toString('base64')}</data> </array>
      <key>com.apple.application-identifier</key> <string>${v.app}</string>
      <key>com.apple.developer.aps-environment</key> <string>${v.aps}</string> ${v.domains}
      <key>ExpirationDate</key> <date>${v.expires}</date> <key>ProvisionsAllDevices</key> ${v.all}`;
  };
  assert.equal(profileProblem(profile(), sha1), null);
  assert.match(profileProblem(profile({ app: '87P39MB3U6.org.gitterdone.app' }), sha1), /not 87P39MB3U6/);
  assert.match(profileProblem(profile({ aps: 'development' }), sha1), /push/);
  assert.match(profileProblem(profile({ domains: '' }), sha1), /associated domains/);
  assert.match(profileProblem(profile({ all: '<false/>' }), sha1), /Developer ID/);
  assert.match(profileProblem(profile({ expires: '2020-01-01T00:00:00Z' }), sha1), /expired/);
  assert.match(profileProblem(profile(), 'f'.repeat(40)), /certificate/);
});
