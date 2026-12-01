// A small markdown reader for transcript text. It returns a tree of plain objects, never markup; the renderer builds DOM nodes from it.
// Blocks: p, h (level 1-3), code (text, lang), pre (a table, kept as it is), quote (blocks), ul / ol (items: { inline, blocks }).
// Inline: text, strong, em, code, link (children, url).

const FENCE = /^\s*```\s*([\w+#.-]*)/;
const ITEM = /^(\s*)([-*+]|\d{1,9}[.)])\s+(.*)$/;
const HEADING = /^\s{0,3}(#{1,6})\s+(.*?)\s*#*\s*$/;
const TABLE = /^\s*\|/;
const QUOTE = /^\s{0,3}>/;

const startsBlock = (line) => FENCE.test(line) || HEADING.test(line) || QUOTE.test(line) || TABLE.test(line) || ITEM.test(line);

export function parseInline(source) {
  const out = [];
  let buffer = '';
  const flush = () => {
    if (buffer) out.push({ type: 'text', text: buffer });
    buffer = '';
  };
  let i = 0;
  while (i < source.length) {
    const char = source[i];
    if (char === '\\' && /[\\`*_{}[\]()#+\-.!>|~]/.test(source[i + 1] ?? '')) {
      buffer += source[i + 1];
      i += 2;
    } else if (char === '`') {
      let run = 1;
      while (source[i + run] === '`') run++;
      const ticks = '`'.repeat(run);
      const end = source.indexOf(ticks, i + run);
      if (end === -1) {
        buffer += ticks;
        i += run;
      } else {
        flush();
        out.push({ type: 'code', text: source.slice(i + run, end).replace(/^ (.*[^ ].*) $/s, '$1') });
        i = end + run;
      }
    } else if (char === '[') {
      const link = /^\[([^\]\n]+)\]\(\s*<?([^\s<>)]+)>?(?:\s+"[^"]*")?\s*\)/.exec(source.slice(i));
      if (link) {
        flush();
        out.push({ type: 'link', url: link[2], children: parseInline(link[1]) });
        i += link[0].length;
      } else {
        buffer += char;
        i++;
      }
    } else if (char === '*' || char === '_') {
      const double = source[i + 1] === char;
      const mark = double ? char + char : char;
      const inner = i + mark.length;
      const end = source.indexOf(mark, inner);
      // An underscore inside a word (snake_case) is not emphasis; a closing mark follows text, not a space.
      const wordy = char === '_' && /\w/.test(source[i - 1] ?? '');
      const closes = end > inner && !/\s/.test(source[inner]) && !/\s/.test(source[end - 1]) && (double || source[end + 1] !== char);
      if (!wordy && closes) {
        flush();
        out.push({ type: double ? 'strong' : 'em', children: parseInline(source.slice(inner, end)) });
        i = end + mark.length;
      } else {
        buffer += mark;
        i += mark.length;
      }
    } else {
      buffer += char;
      i++;
    }
  }
  flush();
  return out;
}

// Items are nested by indentation: an item indented deeper than the one before it opens a list inside it.
function listOf(entries) {
  const root = { type: entries[0].ordered ? 'ol' : 'ul', items: [], start: entries[0].start };
  const stack = [{ indent: entries[0].indent, list: root }];
  for (const entry of entries) {
    while (stack.length > 1 && entry.indent < stack.at(-1).indent) stack.pop();
    let top = stack.at(-1);
    if (entry.indent > top.indent) {
      const parent = top.list.items.at(-1);
      const list = { type: entry.ordered ? 'ol' : 'ul', items: [], start: entry.start };
      parent.blocks.push(list);
      top = { indent: entry.indent, list };
      stack.push(top);
    }
    top.list.items.push({ inline: parseInline(entry.lines.join('\n')), blocks: [] });
  }
  return root;
}

export function parseMarkdown(text) {
  const lines = String(text).replace(/\r\n?/g, '\n').split('\n');
  const blocks = [];
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    let match;
    if (!line.trim()) {
      i++;
    } else if ((match = FENCE.exec(line))) {
      const code = [];
      i++;
      while (i < lines.length && !/^\s*```\s*$/.test(lines[i])) code.push(lines[i++]);
      i++;
      blocks.push({ type: 'code', lang: match[1], text: code.join('\n') });
    } else if ((match = HEADING.exec(line))) {
      blocks.push({ type: 'h', level: Math.min(match[1].length, 3), inline: parseInline(match[2]) });
      i++;
    } else if (QUOTE.test(line)) {
      const quoted = [];
      while (i < lines.length && QUOTE.test(lines[i])) quoted.push(lines[i++].replace(/^\s{0,3}> ?/, ''));
      blocks.push({ type: 'quote', blocks: parseMarkdown(quoted.join('\n')) });
    } else if (TABLE.test(line)) {
      const rows = [];
      while (i < lines.length && TABLE.test(lines[i])) rows.push(lines[i++]);
      blocks.push({ type: 'pre', text: rows.join('\n') });
    } else if (ITEM.test(line)) {
      const entries = [];
      while (i < lines.length) {
        const item = ITEM.exec(lines[i]);
        if (item) {
          const number = /^\d/.test(item[2]) ? Number.parseInt(item[2], 10) : undefined;
          entries.push({ indent: item[1].replace(/\t/g, '    ').length, ordered: number !== undefined, start: number, lines: [item[3]] });
          i++;
        } else if (lines[i].trim() && /^\s/.test(lines[i]) && !FENCE.test(lines[i])) {
          entries.at(-1).lines.push(lines[i++].trim());
        } else if (!lines[i].trim() && ITEM.test(lines[i + 1] ?? '')) {
          i++;
        } else break;
      }
      blocks.push(listOf(entries));
    } else {
      const paragraph = [];
      while (i < lines.length && lines[i].trim() && (!paragraph.length || !startsBlock(lines[i]))) paragraph.push(lines[i++].trim());
      blocks.push({ type: 'p', inline: parseInline(paragraph.join('\n')) });
    }
  }
  return blocks;
}
