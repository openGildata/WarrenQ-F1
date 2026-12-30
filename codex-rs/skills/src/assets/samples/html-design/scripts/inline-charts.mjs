import { readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { validate } from './validate.mjs';

if (process.argv[2] === '-h' || process.argv[2] === '--help') {
  console.log('Usage: node inline-charts.mjs input.html [output.html] [--delivery single-file|bundle|web]');
  process.exit(0);
}
const args = process.argv.slice(2);
const modeIndex = args.indexOf('--delivery');
let delivery = 'single-file';
if (modeIndex >= 0) {
  if (modeIndex !== args.length - 2 || !['single-file', 'bundle', 'web'].includes(args[modeIndex + 1])) throw new Error('Invalid --delivery; expected single-file, bundle or web at end of command');
  delivery = args[modeIndex + 1]; args.splice(modeIndex);
}
const [input, output = input] = args;
if (!input || args.length > 2) throw new Error('Usage: node inline-charts.mjs input.html [output.html] [--delivery single-file|bundle|web]');
const marker = '<script data-report-charts></script>';
const html = readFileSync(resolve(input), 'utf8');
if (html.split(marker).length !== 2) throw new Error('Expected exactly one ' + marker);
const checked = validate(html, { delivery });
if (!checked.ok) throw new Error('Report validation failed before packing:\n' + checked.errors.join('\n'));
const asset = name => readFileSync(fileURLToPath(new URL('../assets/' + name, import.meta.url)), 'utf8');
const safeScript = text => text.replace(/<\/script/gi, '<\\/script');
const bundle = '<script>\n' + safeScript(asset('vendor/echarts.min.js')) + '\n</script>\n<script>\n' + safeScript(asset('report-charts.js')) + '\n</script>';
writeFileSync(resolve(output), html.replace(marker, () => bundle));
console.log('Inlined local chart engine once: ' + resolve(output));
