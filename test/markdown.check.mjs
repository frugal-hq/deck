import assert from 'node:assert/strict';
import { parseMarkdown, parseInline } from '../src/renderer/markdown.mjs';

const text = (value) => ({ type: 'text', text: value });

// Paragraphs split on blank lines; a single newline stays inside the paragraph.
assert.deepEqual(parseMarkdown('one\ntwo\n\nthree'), [
  { type: 'p', inline: [text('one\ntwo')] },
  { type: 'p', inline: [text('three')] },
]);
assert.deepEqual(parseMarkdown(''), []);
assert.deepEqual(parseMarkdown('a\r\n\r\nb').map((block) => block.type), ['p', 'p']);

// Headings clamp to level 3.
assert.deepEqual(parseMarkdown('# A\n## B\n##### C').map((block) => block.level), [1, 2, 3]);
assert.deepEqual(parseMarkdown('## Title')[0].inline, [text('Title')]);

// Inline marks nest and stay out of words and code.
assert.deepEqual(parseInline('a **b *c* d** e'), [
  text('a '),
  { type: 'strong', children: [text('b '), { type: 'em', children: [text('c')] }, text(' d')] },
  text(' e'),
]);
assert.deepEqual(parseInline('use `a*b*c` now'), [text('use '), { type: 'code', text: 'a*b*c' }, text(' now')]);
assert.deepEqual(parseInline('snake_case_name and 2 * 3 * 4'), [text('snake_case_name and 2 * 3 * 4')]);
assert.deepEqual(parseInline('an unclosed `tick and **bold'), [text('an unclosed `tick and **bold')]);
assert.deepEqual(parseInline('\\*not em\\*'), [text('*not em*')]);
assert.deepEqual(parseInline('<b>x</b>'), [text('<b>x</b>')]);

// Links keep their text and url; nothing is made navigable here.
assert.deepEqual(parseInline('see [docs](https://example.com/a?b=1) now'), [
  text('see '),
  { type: 'link', url: 'https://example.com/a?b=1', children: [text('docs')] },
  text(' now'),
]);
assert.deepEqual(parseInline('[a] (b)'), [text('[a] (b)')]);

// Fences keep whitespace, ignore markdown inside, and run to the end when never closed.
assert.deepEqual(parseMarkdown('```js\n  const a = **1**;\n\n    b\n```\nafter'), [
  { type: 'code', lang: 'js', text: '  const a = **1**;\n\n    b' },
  { type: 'p', inline: [text('after')] },
]);
assert.deepEqual(parseMarkdown('```\nopen\n- not a list'), [{ type: 'code', lang: '', text: 'open\n- not a list' }]);

// Lists: kinds, numbering, nesting by indentation, wrapped lines, and a blank line between items.
const list = parseMarkdown('- one\n- two\n  - nested a\n  - nested b\n- three');
assert.equal(list.length, 1);
assert.equal(list[0].type, 'ul');
assert.equal(list[0].items.length, 3);
assert.equal(list[0].items[1].blocks[0].type, 'ul');
assert.deepEqual(list[0].items[1].blocks[0].items.map((item) => item.inline), [[text('nested a')], [text('nested b')]]);
const ordered = parseMarkdown('3. a\n4. b\n    - deep\n5. c')[0];
assert.equal(ordered.type, 'ol');
assert.equal(ordered.start, 3);
assert.equal(ordered.items.length, 3);
assert.equal(ordered.items[1].blocks[0].type, 'ul');
assert.deepEqual(parseMarkdown('- a\n\n- b')[0].items.length, 2);
assert.deepEqual(parseMarkdown('- long\n  wrapped')[0].items[0].inline, [text('long\nwrapped')]);
assert.deepEqual(parseMarkdown('- a\n\ntext').map((block) => block.type), ['ul', 'p']);
assert.deepEqual(parseMarkdown('intro\n- a').map((block) => block.type), ['p', 'ul']);

// Quotes hold blocks of their own.
const quote = parseMarkdown('> # Head\n> - a\n> text');
assert.equal(quote[0].type, 'quote');
assert.deepEqual(quote[0].blocks.map((block) => block.type), ['h', 'ul', 'p']);

// Tables stay as preformatted text.
assert.deepEqual(parseMarkdown('| a | b |\n|---|---|\n| 1 | 2 |'), [{ type: 'pre', text: '| a | b |\n|---|---|\n| 1 | 2 |' }]);

console.log('markdown check ok');
