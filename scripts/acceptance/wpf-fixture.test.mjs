import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import test from 'node:test';

const fixturePath = fileURLToPath(new URL('./Start-TestWindow.ps1', import.meta.url));
const source = await readFile(fixturePath, 'utf8');

test('WPF fixture is ANSI-safe on Windows PowerShell and has no clipboard/input-injection/password-value API', () => {
  assert.match(source, /^[\x00-\x7f]*$/, 'PowerShell 5.1 must not decode UTF-8 Chinese as ANSI');
  // These are security boundaries for this *observer*, not claims about its
  // runtime behavior. A test fixture must not secretly perform the action it
  // is meant to observe or collect passwords as acceptance evidence.
  assert.doesNotMatch(source, /\b(?:SendInput|keybd_event|mouse_event|SetClipboardData|GetClipboardData)\s*\(/);
  assert.doesNotMatch(source, /\b(?:Get-Clipboard|Set-Clipboard|SendKeys)\b/);
  assert.doesNotMatch(source, /PasswordInput\.(?:Password|SecurePassword)\b/);
  assert.doesNotMatch(source, /releaseConfirmed\s*=\s*\$true/i);
});

test('actual XAML exposes the acceptance controls, unique IDs and genuine ambiguity/read-only/password targets', t => {
  const match = source.match(/\$xaml = @'\r?\n([\s\S]*?)\r?\n'@/);
  assert.ok(match, 'The fixture must contain an inspectable XAML document');
  const parsed = spawnSync('python3', ['-c', String.raw`
import json, sys, xml.etree.ElementTree as ET
root = ET.fromstring(sys.stdin.read())
rows = []
for node in root.iter():
    attrs = dict(node.attrib)
    if 'AutomationProperties.AutomationId' in attrs:
        rows.append({'type': node.tag.rsplit('}', 1)[-1], **attrs})
print(json.dumps(rows))
`], { input: match[1], encoding: 'utf8', timeout: 10_000, maxBuffer: 1024 * 1024 });
  if (parsed.error?.code === 'ENOENT') {
    t.skip('Python 3 unavailable: XML contract parsing was not run; Windows -ValidateOnly is still required');
    return;
  }
  assert.ifError(parsed.error);
  assert.equal(parsed.status, 0, parsed.stderr);
  const elements = JSON.parse(parsed.stdout);
  const byId = new Map(elements.map(e => [e['AutomationProperties.AutomationId'], e]));
  assert.equal(byId.size, elements.length, 'AutomationIds must be unique in the current tree');
  assert.equal(byId.get('fixture.editor')?.type, 'TextBox');
  assert.equal(byId.get('fixture.editor')?.AcceptsReturn, 'True');
  assert.equal(byId.get('fixture.readonly')?.IsReadOnly, 'True');
  assert.equal(byId.get('fixture.password')?.type, 'PasswordBox');
  assert.equal(byId.get('fixture.disabled')?.IsEnabled, 'False');
  assert.equal(byId.get('fixture.duplicate.one')?.Content, 'Same name');
  assert.equal(byId.get('fixture.duplicate.two')?.Content, 'Same name');
  for (const point of ['nw', 'n', 'ne', 'w', 'center', 'e', 'sw', 's', 'se']) {
    assert.equal(byId.get(`fixture.target.${point}`)?.type, 'Button');
  }
  for (const id of ['fixture.increment', 'fixture.counter', 'fixture.replace.node', 'fixture.dynamic.host', 'fixture.drag.handle', 'fixture.scroll.area', 'fixture.snapshot']) {
    assert.ok(byId.has(id), `${id} is part of the documented acceptance target contract`);
  }
});

test('Windows PowerShell parses the script and loads real WPF XAML without showing a window', {
  skip: process.platform !== 'win32' ? 'Windows runtime unavailable; no PowerShell/WPF execution claim' : false,
}, () => {
  const checked = spawnSync('powershell.exe', ['-NoProfile', '-STA', '-File', fixturePath, '-ValidateOnly'], {
    encoding: 'utf8', timeout: 30_000, maxBuffer: 1024 * 1024,
  });
  assert.ifError(checked.error);
  assert.equal(checked.status, 0, `${checked.stderr}\n${checked.stdout}`);
  assert.match(checked.stdout, /No window was shown\. This is not remote-input or UIA acceptance\./);
});
