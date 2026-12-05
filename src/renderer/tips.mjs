// One shared tooltip for every [data-tip], in a popover: it renders in the top layer, so sidebars and dialogs cannot clip it.
// Used by the main window (app.js) and Deck Rec (rec.mjs); Settings > Tooltips places it above, below or never.
const DELAY = 400;
const GAP = 6;
const EDGE = 8;
// frugal: the default Windows arrow; a larger or custom cursor can still reach a tip placed below it.
const CURSOR = 20;

export const tooltipPlacement = () => localStorage.getItem('tooltipPlacement') ?? 'above';

function node(tag, className, text) {
  const element = document.createElement(tag);
  if (className) element.className = className;
  if (text !== undefined) element.textContent = text;
  return element;
}

// A labelled tip: the title, then each label muted beside its value.
function richTip({ title, rows, hint }) {
  const content = document.createDocumentFragment();
  const list = node('dl', 'tooltip__rows');
  for (const [label, value] of rows) list.append(node('dt', null, label), node('dd', null, value));
  content.append(node('strong', 'tooltip__title', title), list, node('p', 'tooltip__hint', hint));
  return content;
}

// keyText turns a data-kbd value into the keys shown at the end of the tip. Returns aim(target), where null closes the tip.
export function initTooltips(tooltip, keyText = (kbd) => kbd) {
  let target = null;
  let pointer = null;
  let timer;

  function open() {
    if (!target.isConnected) return;
    const rich = target.tipRich;
    tooltip.classList.toggle('tooltip--rich', Boolean(rich));
    if (rich) tooltip.replaceChildren(richTip(rich));
    else if (target.tipContent) tooltip.replaceChildren(target.tipContent);
    else tooltip.textContent = target.dataset.tip;
    // A shortcut ends the tip as a key.
    const kbd = rich ? null : target.dataset.kbd;
    if (kbd) tooltip.append(node('kbd', null, keyText(kbd)));
    target.setAttribute('aria-describedby', tooltip.id);
    tooltip.showPopover();
    const anchor = target.getBoundingClientRect();
    const { offsetWidth: width, offsetHeight: height } = tooltip;
    // Clear of the cursor, which hangs below its hot spot: above it by default, or below with room for the arrow.
    const top = pointer ?? anchor.top;
    const above = Math.min(anchor.top, top) - height - GAP;
    const below = Math.max(anchor.bottom, pointer == null ? 0 : top + CURSOR) + GAP;
    const fitsAbove = above >= EDGE;
    const fitsBelow = below + height <= innerHeight - EDGE;
    const preferAbove = tooltipPlacement() === 'above';
    tooltip.style.top = `${(preferAbove ? fitsAbove || !fitsBelow : !fitsBelow && fitsAbove) ? above : below}px`;
    tooltip.style.left = `${Math.min(Math.max(EDGE, anchor.left + (anchor.width - width) / 2), innerWidth - width - EDGE)}px`;
  }

  function close() {
    clearTimeout(timer);
    if (tooltip.matches(':popover-open')) tooltip.hidePopover();
  }

  function aim(next) {
    if (next === target) return;
    target?.removeAttribute('aria-describedby');
    close();
    target = next?.dataset.tip && tooltipPlacement() !== 'never' ? next : null;
    if (target) timer = setTimeout(open, DELAY);
  }

  document.addEventListener('pointerover', (event) => aim(event.target.closest('[data-tip]')));
  document.addEventListener('pointermove', (event) => {
    pointer = event.clientY;
  }, { passive: true });
  document.addEventListener('focusin', (event) => {
    if (!event.target.matches(':focus-visible')) return;
    pointer = null; // A keyboard tip sits by its anchor, wherever the mouse rests.
    aim(event.target.closest('[data-tip]'));
  });
  document.addEventListener('focusout', () => aim(null));
  document.documentElement.addEventListener('pointerleave', () => aim(null));
  document.addEventListener('pointerdown', close, true);
  document.addEventListener('keydown', close, true);
  return aim;
}
