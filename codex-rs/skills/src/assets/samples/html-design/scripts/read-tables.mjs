import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';
import { marked } from 'marked';

export function readTables(bytes, encoding = 'utf-8') {
  const source = new TextDecoder(encoding, { fatal: true }).decode(bytes);
  // Tool spills omit blank lines between pipe tables and source headings.
  const lines = source.split(/\r?\n/);
  const normalized = lines.map((line, i) => i && lines[i - 1].trimStart().startsWith('|') !== line.trimStart().startsWith('|') ? '\n' + line : line).join('\n');
  const tables = [];
  let context = '';
  for (const token of marked.lexer(normalized)) {
    if (['heading', 'paragraph', 'html'].includes(token.type)) context = token.text || token.raw;
    if (token.type !== 'table') continue;
    tables.push({ index: tables.length, context: context.slice(0, 180), columns: token.header.map(c => c.text), rows: token.rows.map(row => row.map(c => c.text)) });
  }
  return tables;
}
if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const args = process.argv.slice(2);
  if (args[0] === '-h' || args[0] === '--help') {
    console.log('Usage: node read-tables.mjs file.md [--table N] [--encoding ENC]');
  } else {
    const encodingAt = args.indexOf('--encoding');
    const tableAt = args.indexOf('--table');
    try {
      const tables = readTables(readFileSync(args[0]), encodingAt < 0 ? 'utf-8' : args[encodingAt + 1]);
      if (tableAt >= 0) {
        const index = Number(args[tableAt + 1]);
        if (!Number.isInteger(index) || !tables[index]) throw new Error('Unknown table index');
        console.log(JSON.stringify(tables[index]));
      } else console.log(JSON.stringify(tables.map(({ rows, ...table }) => ({ ...table, rowCount: rows.length, sample: rows.slice(0, 1) })), null, 2));
    } catch (error) { console.error(error.message); process.exitCode = 1; }
  }
}
