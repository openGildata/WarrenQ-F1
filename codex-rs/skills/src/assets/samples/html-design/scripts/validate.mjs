import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';
import { parse } from 'parse5';
import { checkImageDependencies } from './image-dependencies.mjs';

export function validate(source, { delivery = 'single-file' } = {}) {
  const errors = [], warnings = [], ids = new Set(), anchors = [], explicit = new Set(), chartBlocks = [];
  const doc = parse(source, { sourceCodeLocationInfo: true, onParseError: e => warnings.push(e.code + ':' + e.startLine) });
  let title = '';
  function visit(node) {
    if (node.tagName && node.sourceCodeLocation) explicit.add(node.tagName);
    const requiresEnd = ['html', 'head', 'body', 'div', 'section', 'nav', 'main', 'header', 'footer', 'table', 'script', 'style', 'a', 'button'];
    if (requiresEnd.includes(node.tagName) && node.sourceCodeLocation && !node.sourceCodeLocation.endTag) {
      errors.push('Missing closing tag: ' + node.tagName);
    }
    const attrs = Object.fromEntries((node.attrs || []).map(a => [a.name, a.value]));
    if (attrs.id) {
      if (ids.has(attrs.id)) errors.push('Duplicate ID: ' + attrs.id);
      ids.add(attrs.id);
    }
    if (node.tagName === 'a' && attrs.href?.startsWith('#') && attrs.href.length > 1) anchors.push(attrs.href.slice(1));
    if (node.tagName === 'title') title = (node.childNodes || []).map(n => n.value || '').join('').trim();
    if (node.tagName === 'script' && Object.hasOwn(attrs, 'data-report-chart')) {
      chartBlocks.push({ text: (node.childNodes || []).map(n => n.value || '').join(''), attrs, line: node.sourceCodeLocation?.startLine });
    }
    for (const child of node.childNodes || []) visit(child);
  }
  visit(doc);
  const images = checkImageDependencies(doc, delivery);
  errors.push(...images.errors);
  warnings.push(...images.warnings);
  const chartIds = new Set();
  const record = value => value !== null && typeof value === 'object' && !Array.isArray(value);
  for (const [index, block] of chartBlocks.entries()) {
    const label = 'Chart ' + (block.attrs['data-report-chart'] || index + 1) + ' at line ' + block.line;
    if (block.attrs.type !== 'application/json') errors.push(label + ': expected type="application/json"');
    let spec;
    try { spec = JSON.parse(block.text); }
    catch (error) { errors.push(label + ': invalid JSON: ' + error.message); continue; }
    if (!record(spec)) { errors.push(label + ': configuration must be an object'); continue; }
    if (typeof spec.id !== 'string' || !spec.id.trim()) errors.push(label + ': missing nonempty chart id');
    else {
      if (!ids.has(spec.id)) errors.push(label + ': missing chart container: ' + spec.id);
      if (chartIds.has(spec.id)) errors.push(label + ': duplicate chart configuration: ' + spec.id);
      chartIds.add(spec.id);
      if (block.attrs['data-report-chart'] && block.attrs['data-report-chart'] !== spec.id) errors.push(label + ': marker and configuration id differ');
    }
    if (!record(spec.option)) { errors.push(label + ': option must be an object'); continue; }
    const series = Array.isArray(spec.option.series) ? spec.option.series : [spec.option.series];
    if (!series.length || series.some(s => !record(s) || typeof s.type !== 'string' || !s.type.trim())) errors.push(label + ': series must contain typed series objects');
  }
  for (const tag of ['html', 'head', 'body']) if (!explicit.has(tag)) errors.push('Missing explicit ' + tag);
  if (!title) errors.push('Missing nonempty title');
  for (const anchor of anchors) {
    let target = anchor;
    try { target = decodeURIComponent(anchor); } catch { errors.push('Invalid anchor encoding: ' + anchor); }
    if (!ids.has(target)) errors.push('Missing anchor target: ' + target);
  }
  if (warnings.some(w => w.startsWith('eof-'))) errors.push('Unexpected end inside markup');
  return { ok: !errors.length, errors, warnings, chartsChecked: chartBlocks.length, imagesChecked: images.imagesChecked, delivery, coverage: 'HTML structure, IDs, anchors, strict chart JSON, container/series contracts and literal image/CSS resource references for the selected delivery mode; not dynamic JS URLs, nested embedded SVG/CSS dependencies, resource existence/decoding, network access, visual, factual or full runtime validation.' };
}
if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    const [file, ...flags] = process.argv.slice(2);
    if (file === '-h' || file === '--help') console.log('Usage: node validate.mjs file.html [--delivery single-file|bundle|web]');
    else if (!file || flags.length && (flags.length !== 2 || flags[0] !== '--delivery' || !['single-file', 'bundle', 'web'].includes(flags[1]))) throw new Error('Usage: node validate.mjs file.html [--delivery single-file|bundle|web]');
    else {
      const result = validate(readFileSync(file, 'utf8'), { delivery: flags[1] || 'single-file' });
      console.log(JSON.stringify(result, null, 2));
      process.exitCode = result.ok ? 0 : 1;
    }
  } catch (error) { console.error(error.message); process.exitCode = 2; }
}
