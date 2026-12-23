// Refuses a provisioning profile that would not let the signed Mac app open. macOS will not launch an app
// whose entitlements its profile doesn't cover, and the auto-updater would hand that app to everyone.
//   node scripts/check-provisioning-profile.mjs <profile> <SHA-1 of the signing certificate>
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

/** What is wrong with a decoded profile (XML plist), or null. */
export function profileProblem(plist, certificateSha1, now = new Date()) {
  const value = (key) => plist.match(new RegExp(`<key>${key.replaceAll('.', '\\.')}</key>\\s*(?:<(?:string|date)>([^<]*)</(?:string|date)>|<(true)/>)`))?.slice(1).find(Boolean);
  const app = value('com.apple.application-identifier');
  if (app !== '87P39MB3U6.org.gitterdone.desktop') return `it is for ${app ?? 'no Mac app'}, not 87P39MB3U6.org.gitterdone.desktop`;
  if (value('com.apple.developer.aps-environment') !== 'production') return 'it has no production push notifications: turn them on for the App ID, then make the profile again';
  if (!plist.includes('<key>com.apple.developer.associated-domains</key>')) return 'it has no associated domains, which passkeys need: turn them on for the App ID, then make the profile again';
  if (value('ProvisionsAllDevices') !== 'true') return 'it is not a Developer ID profile';
  if (!(new Date(value('ExpirationDate')) > now)) return 'it has expired';
  const certificates = plist.match(/<key>DeveloperCertificates<\/key>\s*<array>([\s\S]*?)<\/array>/)?.[1] ?? '';
  const prints = [...certificates.matchAll(/<data>([\s\S]*?)<\/data>/g)]
    .map(([, data]) => createHash('sha1').update(Buffer.from(data, 'base64')).digest('hex').toUpperCase());
  if (!prints.includes(certificateSha1.toUpperCase())) return 'it was made for another Developer ID certificate than the one that signs the app';
  return null;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [, , file, sha1 = ''] = process.argv;
  readFileSync(file);
  const plist = execFileSync('security', ['cms', '-D', '-i', file], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] });
  const problem = profileProblem(plist, sha1);
  if (problem) { console.error(`::error::The Mac provisioning profile can't be used: ${problem}.`); process.exit(1); }
  console.log('The provisioning profile covers the Mac app, push notifications, passkeys and the signing certificate.');
}
