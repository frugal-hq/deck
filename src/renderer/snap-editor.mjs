// Deck Snap's annotation editor, drawn on #snap-canvas. The canvas always holds what an action exports: the capture with
// its annotations, cropped. Selection and crop marks live in the #marks-ui overlay, so they are never exported.
// Shapes are in capture pixels and stay objects until export. The first part is pure; test/snap.check.mjs imports it.
import { t } from './i18n.mjs';

export const SIZES = { s: 2, m: 4, l: 7 };
export const LAYOUTS = ['a', 'b', 'c'];
export const EMPTY = Object.freeze({ shapes: Object.freeze([]), crop: null });
const AREAS = ['rect', 'pixel', 'blur'];

export const layoutOf = (saved) => (LAYOUTS.includes(saved) ? saved : 'a');

// The editor window for a layout: B adds its side panel (--rec-side), C needs its one-row bottom bar.
export function layoutSize({ width, height }, layout, work) {
  const wanted = layout === 'b' ? width + 352 : layout === 'c' ? Math.max(width, 1120) : width;
  return { width: Math.max(width, Math.min(wanted, work.width - 48)), height };
}

// ---------- History: snapshots of an immutable {shapes, crop} ----------
export const createHistory = (present = EMPTY) => ({ past: [], present, future: [] });
export const commit = (h, next) => (next === h.present ? h : { past: [...h.past, h.present], present: next, future: [] });
export const undo = (h) => (h.past.length ? { past: h.past.slice(0, -1), present: h.past.at(-1), future: [h.present, ...h.future] } : h);
export const redo = (h) => (h.future.length ? { past: [...h.past, h.present], present: h.future[0], future: h.future.slice(1) } : h);

// ---------- Shapes ----------
export const addShape = (doc, shape) => ({ ...doc, shapes: [...doc.shapes, shape] });
export const removeShape = (doc, id) => (doc.shapes.some((s) => s.id === id) ? { ...doc, shapes: doc.shapes.filter((s) => s.id !== id) } : doc);
export const replaceShape = (doc, shape) => ({ ...doc, shapes: doc.shapes.map((s) => (s.id === shape.id ? shape : s)) });

// A new shape from the point where it starts. unit is the capture's pixel density.
export function createShape(type, id, at, { color, size, unit }) {
  if (type === 'pixel' || type === 'blur') return { id, type, x: at.x, y: at.y, w: 0, h: 0, cell: 12 * unit };
  const shape = { id, type, color, size, unit, width: SIZES[size] * unit };
  if (type === 'arrow') return { ...shape, a: at, b: at };
  if (type === 'rect') return { ...shape, x: at.x, y: at.y, w: 0, h: 0 };
  if (type === 'text') return { ...shape, x: at.x, y: at.y, text: '', font: (12 + SIZES[size]) * unit };
  return { ...shape, points: [at] };
}

// A shape in another color or size; redactions have neither.
export function restyle(shape, { color = shape.color, size = shape.size }) {
  if (shape.cell || (color === shape.color && size === shape.size)) return shape;
  const next = { ...shape, color, size, width: SIZES[size] * shape.unit };
  if (shape.type === 'text') next.font = (12 + SIZES[size]) * shape.unit;
  return next;
}

export const boxOf = (a, b) => ({ x: Math.min(a.x, b.x), y: Math.min(a.y, b.y), w: Math.abs(a.x - b.x), h: Math.abs(a.y - b.y) });

// The shape while it is drawn from start to point.
export function drawTo(shape, start, point) {
  if (shape.type === 'arrow') return { ...shape, b: point };
  if (AREAS.includes(shape.type)) return { ...shape, ...boxOf(start, point) };
  return { ...shape, points: [...shape.points, point] };
}

// Too small to keep: a click, not a drag.
export function isEmpty(shape) {
  if (shape.type === 'text') return !shape.text.trim();
  if (AREAS.includes(shape.type)) return shape.w < 3 || shape.h < 3;
  if (shape.type === 'arrow') return Math.hypot(shape.b.x - shape.a.x, shape.b.y - shape.a.y) < 3;
  return shape.points.length < 2;
}

export function moveShape(shape, dx, dy) {
  const move = (p) => ({ x: p.x + dx, y: p.y + dy });
  if (shape.type === 'arrow') return { ...shape, a: move(shape.a), b: move(shape.b) };
  if (shape.points) return { ...shape, points: shape.points.map(move) };
  return { ...shape, x: shape.x + dx, y: shape.y + dy };
}

// The text's label: its left edge and vertical middle are the shape's point. measure(text, font) is the text's width.
export function labelBox(shape, measure) {
  const h = shape.font * 1.8;
  return { x: shape.x, y: shape.y - h / 2, w: measure(shape.text, shape.font) + shape.font * 1.3, h };
}

const stroke = (shape) => (shape.type === 'marker' ? shape.width * 4 : shape.width);

export function boundsOf(shape, measure) {
  if (shape.type === 'text') return labelBox(shape, measure);
  if (AREAS.includes(shape.type)) return { x: shape.x, y: shape.y, w: shape.w, h: shape.h };
  const points = shape.points ?? [shape.a, shape.b];
  const xs = points.map((p) => p.x);
  const ys = points.map((p) => p.y);
  const pad = stroke(shape) / 2;
  const [x, y] = [Math.min(...xs) - pad, Math.min(...ys) - pad];
  return { x, y, w: Math.max(...xs) + pad - x, h: Math.max(...ys) + pad - y };
}

function toSegment(p, a, b) {
  const [dx, dy] = [b.x - a.x, b.y - a.y];
  const along = dx || dy ? Math.min(Math.max(((p.x - a.x) * dx + (p.y - a.y) * dy) / (dx * dx + dy * dy), 0), 1) : 0;
  return Math.hypot(p.x - a.x - along * dx, p.y - a.y - along * dy);
}

const inside = (p, { x, y, w, h }, pad = 0) => p.x >= x - pad && p.x <= x + w + pad && p.y >= y - pad && p.y <= y + h + pad;

// Lines and outlines are hit on their stroke, labels and redactions anywhere inside.
function hits(shape, p, slack, measure) {
  if (shape.type === 'text' || shape.cell) return inside(p, boundsOf(shape, measure), slack);
  const reach = stroke(shape) / 2 + slack;
  if (shape.type === 'rect') return inside(p, shape, reach) && !inside(p, shape, -reach);
  const points = shape.points ?? [shape.a, shape.b];
  return points.slice(1).some((b, i) => toSegment(p, points[i], b) <= reach);
}

// The topmost shape under a point, or null.
export const hitTest = (shapes, point, slack, measure) => shapes.findLast((shape) => hits(shape, point, slack, measure)) ?? null;

// ---------- Crop ----------
export const visibleArea = (doc, width, height) => doc.crop ?? { x: 0, y: 0, w: width, h: height };

export function intersect(a, b) {
  const [x, y] = [Math.max(a.x, b.x), Math.max(a.y, b.y)];
  const [w, h] = [Math.min(a.x + a.w, b.x + b.w) - x, Math.min(a.y + a.h, b.y + b.h) - y];
  return w > 0 && h > 0 ? { x, y, w, h } : null;
}

// The crop a drag asks for: whole pixels inside what shows now, or null under 8 pixels a side.
export function cropTo(a, b, area) {
  const box = boxOf(a, b);
  const [x, y] = [Math.floor(box.x), Math.floor(box.y)];
  const kept = intersect({ x, y, w: Math.ceil(box.x + box.w) - x, h: Math.ceil(box.y + box.h) - y }, area);
  return kept && kept.w >= 8 && kept.h >= 8 ? kept : null;
}

// A pointer position inside the shown image (CSS pixels of boxWidth × boxHeight) in capture pixels, kept inside it.
export function toImage(cx, cy, boxWidth, boxHeight, area) {
  const clamp = (value) => Math.min(Math.max(value, 0), 1);
  return { x: area.x + clamp(cx / boxWidth) * area.w, y: area.y + clamp(cy / boxHeight) * area.h };
}

// ---------- Page ----------
const TOOL_KEYS = { v: 'select', a: 'arrow', r: 'rect', t: 'text', p: 'pen', h: 'marker', x: 'pixel', b: 'blur', c: 'crop' };

// Wires the editor in snap.html. onLayout runs after the layout setting changes.
export function initEditor({ onLayout }) {
  const $ = (id) => document.getElementById(id);
  const $$ = (selector) => [...document.querySelectorAll(selector)];
  const editor = $('editor');
  const canvas = $('snap-canvas');
  const shot = $('shot');
  const marks = $('marks-ui');
  const tools = $('tools');
  const ctx = canvas.getContext('2d');
  const family = getComputedStyle(canvas).fontFamily;
  const font = (px) => `500 ${px}px ${family}`;
  const measure = (text, px) => {
    ctx.font = font(px);
    return ctx.measureText(text).width;
  };

  let layout = layoutOf(localStorage.getItem('snapLayout'));
  let image = null;
  let history = createHistory();
  let tool = 'arrow';
  let color = '#e5383b';
  let size = 'm';
  let unit = 1;
  let nextId = 1;
  let selected = null;
  // The pointer's drag: {kind: 'draw' | 'move' | 'crop', start, shape, from}.
  let drag = null;
  // The text being typed: {shape, input}.
  let typing = null;
  let crop = null;

  const reading = () => editor.classList.contains('ocr');
  const area = () => visibleArea(history.present, image.width, image.height);
  const find = (id) => history.present.shapes.find((shape) => shape.id === id) ?? null;

  function drawShape(shape, view) {
    ctx.save();
    ctx.strokeStyle = ctx.fillStyle = shape.color;
    ctx.lineWidth = shape.width;
    ctx.lineJoin = ctx.lineCap = 'round';
    ctx.beginPath();
    if (shape.cell) redact(shape, view);
    else if (shape.type === 'arrow') {
      const { a, b } = shape;
      const angle = Math.atan2(b.y - a.y, b.x - a.x);
      const length = 8 * shape.unit + shape.width * 3;
      const at = (turn, far) => [b.x - far * Math.cos(angle + turn), b.y - far * Math.sin(angle + turn)];
      ctx.moveTo(a.x, a.y);
      ctx.lineTo(...at(0, Math.min(length * 0.7, Math.hypot(b.x - a.x, b.y - a.y))));
      ctx.stroke();
      ctx.beginPath();
      ctx.moveTo(b.x, b.y);
      ctx.lineTo(...at(0.45, length));
      ctx.lineTo(...at(-0.45, length));
      ctx.fill();
    } else if (shape.type === 'rect') {
      ctx.roundRect(shape.x, shape.y, shape.w, shape.h, 6 * shape.unit);
      ctx.stroke();
    } else if (shape.type === 'text') {
      const box = labelBox(shape, measure);
      ctx.roundRect(box.x, box.y, box.w, box.h, 7 * shape.unit);
      ctx.fill();
      ctx.fillStyle = '#fff';
      ctx.textBaseline = 'middle';
      ctx.fillText(shape.text, shape.x + shape.font * 0.65, shape.y);
    } else {
      if (shape.type === 'marker') {
        ctx.globalAlpha = 0.4;
        ctx.lineWidth = stroke(shape);
        ctx.lineCap = 'butt';
      }
      for (const p of shape.points) ctx.lineTo(p.x, p.y);
      ctx.stroke();
    }
    ctx.restore();
  }

  // Pixelate and blur replace the area with a few samples of it, scaled back up sharp or smooth.
  function redact(shape, view) {
    const part = intersect(shape, view);
    if (!part) return;
    const small = Object.assign(document.createElement('canvas'), { width: Math.ceil(part.w / shape.cell), height: Math.ceil(part.h / shape.cell) });
    const into = small.getContext('2d');
    into.imageSmoothingQuality = 'high';
    into.drawImage(canvas, part.x - view.x, part.y - view.y, part.w, part.h, 0, 0, small.width, small.height);
    ctx.imageSmoothingEnabled = shape.type === 'blur';
    ctx.drawImage(small, part.x, part.y, part.w, part.h);
  }

  function render() {
    if (!image) return;
    const view = area();
    const [width, height] = [Math.round(view.w), Math.round(view.h)];
    if (canvas.width !== width || canvas.height !== height) Object.assign(canvas, { width, height });
    shot.style.setProperty('--r', String(width / height));
    shot.style.setProperty('--w', `${width / devicePixelRatio}px`);
    $('ocr-boxes').setAttribute('viewBox', `0 0 ${width} ${height}`);
    marks.setAttribute('viewBox', `${view.x} ${view.y} ${view.w} ${view.h}`);
    ctx.clearRect(0, 0, width, height);
    ctx.drawImage(image, view.x, view.y, view.w, view.h, 0, 0, width, height);
    let { shapes } = history.present;
    if (drag?.kind === 'draw') shapes = [...shapes, drag.shape];
    else if (drag?.kind === 'move') shapes = shapes.map((shape) => (shape.id === drag.shape.id ? drag.shape : shape));
    ctx.translate(-view.x, -view.y);
    for (const shape of shapes) if (shape.id !== typing?.shape.id) drawShape(shape, view);
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    drawMarks(shapes, view);
  }

  function drawMarks(shapes, view) {
    const node = (name, attributes) => {
      const element = document.createElementNS('http://www.w3.org/2000/svg', name);
      for (const [key, value] of Object.entries(attributes)) element.setAttribute(key, value);
      return element;
    };
    const nodes = [];
    const chosen = shapes.find((shape) => shape.id === selected);
    if (chosen && !typing) {
      const { x, y, w, h } = boundsOf(chosen, measure);
      nodes.push(node('rect', { class: 'mark-selected', x, y, width: w, height: h }));
    }
    if (tool === 'crop' && crop) {
      const { x, y, w, h } = crop;
      nodes.push(node('path', { class: 'mark-shade', 'fill-rule': 'evenodd', d: `M${view.x} ${view.y}h${view.w}v${view.h}h${-view.w}Z M${x} ${y}h${w}v${h}h${-w}Z` }));
      nodes.push(node('rect', { class: 'mark-crop', x, y, width: w, height: h }));
    }
    marks.replaceChildren(...nodes);
  }

  // The controls: pressed tool, color and size (the selected shape's), undo and redo, the crop bar.
  function sync() {
    const chosen = find(selected);
    for (const button of $$('#tools [data-tool]')) button.setAttribute('aria-pressed', String(button.dataset.tool === tool));
    for (const button of $$('#tools button.sw')) button.setAttribute('aria-pressed', String(button.dataset.c === (chosen?.color ?? color)));
    for (const input of $$('input[name="stroke"]')) input.checked = input.value === (chosen?.size ?? size);
    for (const button of $$('[data-edit="undo"]')) button.disabled = !history.past.length;
    for (const button of $$('[data-edit="redo"]')) button.disabled = !history.future.length;
    shot.dataset.tool = tool;
    $('cropbar').hidden = tool !== 'crop' || reading();
    $('crop-size').textContent = crop ? t('snap.editor.crop.keep', { width: crop.w, height: crop.h }) : t('snap.editor.crop.hint');
    $('crop-apply').disabled = !crop;
    $('side').setAttribute('aria-label', t(reading() ? 'snap.ocr.title' : 'snap.editor.options'));
  }

  const draw = () => {
    render();
    sync();
  };

  // A change to what an export holds.
  function changed(next) {
    history = next;
    if (!find(selected)) selected = null;
    draw();
    canvas.dispatchEvent(new CustomEvent('snap-edited'));
  }
  const apply = (doc) => {
    if (doc !== history.present) changed(commit(history, doc));
    else draw();
  };
  const step = (move) => {
    finish();
    const next = move(history);
    if (next !== history) changed(next);
  };

  function setTool(next) {
    finish();
    tool = next;
    crop = null;
    if (tool !== 'select') selected = null;
    draw();
  }

  function type(shape) {
    const view = area();
    const input = Object.assign(document.createElement('input'), { type: 'text', className: 'snap-text', value: shape.text, spellcheck: false });
    input.setAttribute('aria-label', t('snap.editor.tool.text'));
    Object.assign(input.style, {
      left: `${((shape.x - view.x) / view.w) * 100}%`,
      top: `${((shape.y - view.y) / view.h) * 100}%`,
      fontSize: `${(shape.font * shot.clientWidth) / view.w}px`,
      background: shape.color,
    });
    typing = { shape, input };
    input.onkeydown = (event) => {
      // Save, Extract text and Send go on to the window's shortcuts, which end the text first.
      if (event.ctrlKey && ['s', 'e', 'enter'].includes(event.key.toLowerCase())) return;
      event.stopPropagation();
      if (event.isComposing) return;
      if (event.key === 'Escape') endText(false);
      else if (event.key === 'Enter') endText(true);
      else return;
      event.preventDefault();
    };
    // Leaving the field keeps the text.
    input.onblur = () => endText(true);
    shot.append(input);
    input.focus();
    draw();
  }

  function endText(keep) {
    if (!typing) return;
    const { shape, input } = typing;
    typing = null;
    input.remove();
    const text = input.value.trim();
    const old = find(shape.id);
    if (!keep || text === (old?.text ?? '')) return draw();
    if (!text) return apply(removeShape(history.present, shape.id));
    apply(old ? replaceShape(history.present, { ...shape, text }) : addShape(history.present, { ...shape, text }));
  }

  function release() {
    if (!drag) return;
    const { kind, shape, from } = drag;
    drag = null;
    if (kind === 'draw' && !isEmpty(shape)) apply(addShape(history.present, shape));
    else if (kind === 'move' && shape !== from) apply(replaceShape(history.present, shape));
    else draw();
  }

  // Ends what is in progress, so an export holds it.
  function finish() {
    release();
    endText(true);
  }

  const pointAt = (event) => {
    const box = canvas.getBoundingClientRect();
    return toImage(event.clientX - box.left, event.clientY - box.top, box.width, box.height, area());
  };
  const under = (point) => hitTest(history.present.shapes, point, (6 * area().w) / canvas.getBoundingClientRect().width, measure);

  shot.addEventListener('pointerdown', (event) => {
    if (event.button !== 0 || !image || reading() || event.target.matches('.snap-text')) return;
    event.preventDefault();
    finish();
    const start = pointAt(event);
    if (tool === 'text') {
      const old = under(start);
      return type(old?.type === 'text' ? old : createShape('text', nextId++, start, { color, size, unit }));
    }
    shot.setPointerCapture(event.pointerId);
    if (tool === 'select') {
      const shape = under(start);
      selected = shape?.id ?? null;
      if (shape) drag = { kind: 'move', start, shape, from: shape };
    } else if (tool === 'crop') {
      crop = null;
      drag = { kind: 'crop', start };
    } else drag = { kind: 'draw', start, shape: createShape(tool, nextId++, start, { color, size, unit }) };
    draw();
  });
  shot.addEventListener('pointermove', (event) => {
    if (!drag) return;
    const point = pointAt(event);
    if (drag.kind === 'draw') drag.shape = drawTo(drag.shape, drag.start, point);
    else if (drag.kind === 'move') drag.shape = moveShape(drag.from, point.x - drag.start.x, point.y - drag.start.y);
    else crop = cropTo(drag.start, point, area());
    if (drag.kind === 'move' && point.x === drag.start.x && point.y === drag.start.y) drag.shape = drag.from;
    if (drag.kind === 'crop') draw();
    else render();
  });
  shot.addEventListener('pointerup', release);
  shot.addEventListener('pointercancel', release);
  shot.addEventListener('dblclick', (event) => {
    if (tool !== 'select' || reading()) return;
    const shape = under(pointAt(event));
    if (shape?.type === 'text') type(shape);
  });

  function applyCrop() {
    if (!crop) return;
    const kept = crop;
    setTool('select');
    apply({ ...history.present, crop: kept });
  }
  function remove() {
    apply(removeShape(history.present, selected));
  }
  function setStyle(style) {
    const chosen = find(selected);
    if (!chosen) return sync();
    const next = restyle(chosen, style);
    apply(next === chosen ? history.present : replaceShape(history.present, next));
  }

  tools.addEventListener('click', (event) => {
    const button = event.target.closest('button');
    if (button?.dataset.tool) setTool(button.dataset.tool);
    else if (button?.dataset.c) {
      color = button.dataset.c;
      setStyle({ color });
    }
  });
  tools.addEventListener('change', (event) => {
    const input = event.target;
    if (input.name === 'stroke') {
      size = input.value;
      setStyle({ size });
    } else if (input.type === 'color') {
      color = input.value;
      setStyle({ color });
    }
  });
  for (const button of $$('[data-edit]')) button.addEventListener('click', () => step(button.dataset.edit === 'undo' ? undo : redo));
  $('crop-apply').onclick = applyCrop;
  $('crop-cancel').onclick = () => setTool('select');

  // Layout A's toolbar moves by its grip, inside the stage.
  $('tools-grip').onpointerdown = (event) => {
    const grip = event.currentTarget;
    const box = tools.getBoundingClientRect();
    const [dx, dy] = [event.clientX - box.left, event.clientY - box.top];
    grip.setPointerCapture(event.pointerId);
    grip.onpointermove = (move) => {
      const stage = $('stage').getBoundingClientRect();
      Object.assign(tools.style, {
        left: `${Math.min(Math.max(move.clientX - dx - stage.left, 0), stage.width - box.width)}px`,
        top: `${Math.min(Math.max(move.clientY - dy - stage.top, 0), stage.height - box.height)}px`,
        translate: 'none',
      });
    };
    grip.onpointerup = grip.onpointercancel = () => {
      grip.onpointermove = grip.onpointerup = grip.onpointercancel = null;
    };
  };

  // One set of controls, moved into each layout.
  function setLayout(next) {
    layout = layoutOf(next);
    const b = layout === 'b';
    const acts = $('acts');
    editor.dataset.v = layout;
    tools.removeAttribute('style');
    (layout === 'a' ? $('stage') : b ? $('side') : $('foot')).append(tools);
    (layout === 'a' ? $('stage') : $('foot')).append(acts);
    tools.className = layout === 'a' ? 'mini mini--top' : '';
    acts.className = layout === 'a' ? 'mini mini--br' : '';
    for (const node of $$('#tools [data-b]')) node.classList.toggle(node.dataset.b, b);
    for (const button of $$('#tools [data-tool]')) button.className = b ? 'tool fr' : 'tool btn btn--icon btn--ghost';
    const send = $('send');
    send.className = b ? 'recbtn' : 'btn btn--accent';
    send.firstElementChild.className = b ? 'recbtn__dot' : '';
    for (const item of $$('#snap-settings [data-layout]')) item.setAttribute('aria-checked', String(item.dataset.layout === layout));
  }
  $('snap-settings').addEventListener('click', (event) => {
    const item = event.target.closest('[data-layout]');
    if (!item) return;
    localStorage.setItem('snapLayout', item.dataset.layout);
    setLayout(item.dataset.layout);
    $('snap-settings').hidePopover();
    onLayout();
  });

  function reset() {
    // Removing a focused field blurs it: forget it first, or its text lands on the picture being dropped.
    const input = typing?.input;
    image = drag = typing = crop = selected = null;
    input?.remove();
    history = createHistory();
    marks.replaceChildren();
    if (tool === 'crop') tool = 'arrow';
    sync();
  }
  canvas.addEventListener('snap-image', ({ detail }) => {
    reset();
    image = detail.image;
    unit = Math.max(1, devicePixelRatio);
    draw();
  });

  // The editor's keys; true when the key was one of them.
  function key(event) {
    if (!image || reading() || event.altKey || event.metaKey || event.target.matches('input[type="text"], textarea, select')) return false;
    const name = event.key.toLowerCase();
    if (event.ctrlKey) {
      if (name === 'z') step(event.shiftKey ? redo : undo);
      else if (name === 'y' && !event.shiftKey) step(redo);
      else return false;
    } else if ((name === 'delete' || name === 'backspace') && selected !== null) remove();
    else if (name === 'enter' && tool === 'crop' && crop && !event.target.closest('button')) applyCrop();
    else if (name === 'escape') {
      if (drag) {
        drag = crop = null;
        draw();
      } else if (tool === 'crop') setTool('select');
      else if (selected !== null) {
        selected = null;
        draw();
      } else return false;
    } else if (!event.shiftKey && Object.hasOwn(TOOL_KEYS, name)) setTool(TOOL_KEYS[name]);
    else return false;
    event.preventDefault();
    return true;
  }

  setLayout(layout);
  sync();
  return { key, finish, reset, sync, layout: () => layout };
}
