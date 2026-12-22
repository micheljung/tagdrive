// CI gate (plan M6): total gzip size of the built JavaScript must stay below 150 KB.
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { gzipSync } from 'node:zlib';

const LIMIT = 150 * 1024;
const dir = new URL('../dist/assets/', import.meta.url).pathname;
let total = 0;
for (const f of readdirSync(dir)) {
  if (!f.endsWith('.js')) continue;
  const p = join(dir, f);
  if (!statSync(p).isFile()) continue;
  const gz = gzipSync(readFileSync(p), { level: 9 }).length;
  total += gz;
  console.log(`${f}: ${(gz / 1024).toFixed(1)} KiB gz`);
}
console.log(`total JS: ${(total / 1024).toFixed(1)} KiB gz (limit ${LIMIT / 1024} KiB)`);
if (total === 0) {
  console.error('no JavaScript found in dist/assets — run `npm run build` first');
  process.exit(1);
}
if (total >= LIMIT) process.exit(1);
