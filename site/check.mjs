// Checks site/public before a deploy: every local file the page names exists, and the CSP in _headers allows exactly the
// page's inline scripts. No dependencies:  node site/check.mjs
import { createHash } from 'node:crypto';
import { existsSync, readFileSync, readdirSync, statSync } from 'node:fs';
import { dirname, join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), 'public');
const html = readFileSync(join(root, 'index.html'), 'utf8');
const problems = [];
const need = (path, from) => {
  const clean = decodeURI(path.split(/[?#]/)[0]).replace(/^\//, '');
  if (clean && !existsSync(join(root, clean))) problems.push(`${from} names ${path}, which is not in site/public`);
};
const local = (u) => u && !/^(?:[a-z][a-z0-9+.-]*:|\/\/|#)/i.test(u);

// The page: attributes, CSS url()s and module imports.
for (const [, u] of html.matchAll(/\s(?:src|href)="([^"]+)"/g)) if (local(u)) need(u, 'index.html');
// Icons named in the diagrams' JSON ("ui:laptop" -> assets/icons/ui-laptop.svg; "tailscale" -> assets/icons/tailscale.svg).
for (const [, icon] of html.matchAll(/"icon"\s*:\s*"([^"]+)"/g)) {
  const [set, name] = icon.includes(':') ? icon.split(':') : ['app', icon];
  need(`assets/icons/${set === 'ui' ? `ui-${name}` : name}.svg`, `diagram icon "${icon}"`);
}
// UI fragments (data-ui="notify" -> assets/ui/notify/{fragment.html,fragment.css,meta.json}).
for (const [, name] of html.matchAll(/data-ui(?:-load)?="([a-z0-9-]+)"/g)) {
  for (const f of ['fragment.html', 'fragment.css', 'meta.json']) need(`assets/ui/${name}/${f}`, `fragment "${name}"`);
}

// Every CSS and JS file under public: its relative url()s and static imports.
const walk = (d) => readdirSync(d).flatMap((n) => (statSync(join(d, n)).isDirectory() ? walk(join(d, n)) : [join(d, n)]));
for (const file of walk(root).filter((f) => /\.(?:css|js)$/.test(f))) {
  const text = readFileSync(file, 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
  const refs = [...text.matchAll(/url\(\s*['"]?([^'")]+)/g), ...text.matchAll(/(?:\bfrom|\bimport\s*\()\s*['"](\.{1,2}\/[^'"]+)['"]/g)];
  for (const [, u] of refs) {
    if (!local(u) || u.includes('${') || u.startsWith('...') || u.startsWith('%23')) continue;
    if (!existsSync(join(dirname(file), u.split(/[?#]/)[0]))) problems.push(`${relative(root, file)} names ${u}, which is missing`);
  }
}

// The CSP's script hashes are the page's inline, executable scripts, no more and no fewer.
const headers = readFileSync(join(root, '_headers'), 'utf8');
const inline = [...html.matchAll(/<script(\s[^>]*)?>([\s\S]*?)<\/script>/g)]
  .filter(([, attrs = '']) => !/\bsrc=/.test(attrs) && !/type="application\/(?:ld\+)?json"/.test(attrs))
  .map(([, , body]) => `'sha256-${createHash('sha256').update(body).digest('base64')}'`)
  .sort();
const csp = headers.match(/^\s+Content-Security-Policy:\s*(.+)$/m)?.[1] ?? '';
const listed = (csp.match(/script-src ([^;]+)/)?.[1] ?? '').split(/\s+/).filter((s) => s.startsWith("'sha256-")).sort();
if (inline.join(' ') !== listed.join(' ')) {
  problems.push(`_headers script-src hashes do not match index.html's inline scripts. Use:\n  ${inline.join(' ')}`);
}

if (problems.length) {
  console.error(problems.join('\n'));
  process.exit(1);
}
console.log(`site/public ok: every named file exists, ${inline.length} inline script hashes match`);
