import { Terminal } from '../../node_modules/@xterm/xterm/lib/xterm.mjs';
import { FitAddon } from '../../node_modules/@xterm/addon-fit/lib/addon-fit.mjs';
import { matchSessions } from './palette.mjs';
import { groupChats, buildTree, indexedHistory } from './chats.mjs';
import { RULE_KEYS, effectiveSet, setActive, emptyDiff, hasRules, chainOf, rulesRoot } from './rules.mjs';
import { parseMarkdown } from './markdown.mjs';
import { catalog, shortModel, sortByScore, unavailableModels } from './opencode-models.mjs';
import { terminalTrustPromptKey } from './trust.mjs';
import { loginNotices } from './notices.mjs';
import { trimSilence, encodeWav, joinChunks, dictatedText, afterLeftover, promptRow } from './voice.mjs';
import { loadLocale, applyI18n, t, tp, languages, currentLanguage, pickLanguage, ago } from './i18n.mjs';
import { initTooltips, tooltipPlacement } from './tips.mjs';
import { createSummaries, lineCapacity, lineChars, lineRoom, visualLines, LINE_MIN, NEEDED_LINES, SUMMARY_ITEMS, TOKENS_PER_TEXT, taskItem, commandItem } from './summaries.mjs';
import { createNotifications, readSettings as readNotifySettings } from './notifications.mjs';
import { deckFrugalItems, frugalItem, isFrugalSettingsCommand, itemText, optionEntry, parseFrugalValue, projectFolders, projectName, serializeFrugalValue } from './frugal-settings.mjs';

await loadLocale();
deck.setLanguage(currentLanguage()).catch((error) => console.warn('i18n:language', error));
applyI18n();

const $ = (id) => document.getElementById(id);
const stage = $('stage');
const settingsDialog = $('settings-dialog');
const chats = new Map();
let activeId = null;
const CLAUDE_UPDATE_NOTICE = 'update:claude-code';
const CLAUDE_LAST_SEEN = 'update.claude.lastSeen';
let claudeVersion;
let claudeHadOldChats = false;
let claudeUpdateWithoutNotice = false;
let deckUpdateAvailable = false;

const token = (name) => getComputedStyle(document.documentElement).getPropertyValue(name).trim();

function icon(name) {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('class', 'icon');
  svg.setAttribute('aria-hidden', 'true');
  const use = document.createElementNS('http://www.w3.org/2000/svg', 'use');
  use.setAttribute('href', `#i-${name}`);
  svg.append(use);
  return svg;
}

// Copies the symbol's shapes in place of <use>, so CSS can reach them: the working icon animates its levels.
function inlineIcon(name) {
  const symbol = $(`i-${name}`);
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('viewBox', symbol.getAttribute('viewBox'));
  svg.append(...[...symbol.children].map((shape) => shape.cloneNode(true)));
  return svg;
}

const STATUS_LABEL = { working: t('chat.status.working'), waiting: t('chat.status.waiting'), replied: t('chat.status.replied') };
// Chats in the middle of a turn, highlighted in the tabs while the switch dialog asks about them.
let switchBusy = new Set();

function disclosure() {
  const chevron = icon('chevron');
  chevron.classList.add('disclosure');
  return chevron;
}
// Scale HTML layers so the working mark can animate on the compositor.
function workingIcon() {
  const pulse = document.createElement('span');
  pulse.className = 'pulse';
  const svg = inlineIcon('working');
  for (const path of [...svg.children]) {
    const level = document.createElement('span');
    const bar = svg.cloneNode(false);
    bar.append(path);
    level.append(bar);
    pulse.append(level);
  }
  return pulse;
}

function statusIcon(status) {
  if (!status) return icon('terminal');
  const mark = status === 'working' ? workingIcon() : inlineIcon(status);
  mark.classList.add('icon', 'status', `status--${status}`);
  mark.setAttribute('role', 'img');
  mark.setAttribute('aria-label', STATUS_LABEL[status]);
  return mark;
}

// Intersection accounts for clipped tabs, collapsed sections and scrolled-out rows.
const animatedStatus = '.status--working, .st:is(.is-running, .is-retrying, .is-background, .is-live), .btn[aria-busy="true"]';
const statusVisibility = new IntersectionObserver((entries) => {
  for (const { target, intersectionRatio } of entries) {
    target.classList.toggle('is-animating', target.isConnected && intersectionRatio >= 0.001 && target.matches(animatedStatus));
  }
}, { threshold: 0.001 });
function watchStatus(element) {
  if (element.isConnected && element.matches(animatedStatus)) statusVisibility.observe(element);
  else {
    statusVisibility.unobserve(element);
    element.classList.remove('is-animating');
  }
}
function watchStatusTree(element) {
  if (element.nodeType !== Node.ELEMENT_NODE) return;
  if (element.matches(animatedStatus)) watchStatus(element);
  if (element.firstElementChild) element.querySelectorAll(animatedStatus).forEach(watchStatus);
}
const statusChanges = new MutationObserver((records) => {
  for (const record of records) {
    if (record.type === 'attributes') watchStatus(record.target);
    else {
      record.removedNodes.forEach(watchStatusTree);
      record.addedNodes.forEach(watchStatusTree);
    }
  }
});
function observeStatus(container) {
  watchStatusTree(container);
  statusChanges.observe(container, { childList: true, subtree: true, attributes: true, attributeFilter: ['aria-busy'] });
}
document.querySelectorAll('#tabs, #groups, #info-panel, dialog, [popover]').forEach(observeStatus);

const ROW_STATE = { working: 'is-running', waiting: 'is-waiting', replied: 'is-replied' };
function setRowStatus(row, status) {
  row.classList.toggle('is-attention', Boolean(chats.get(row.dataset.session)?.attention));
  // A sidebar row always leads with an icon: the terminal at rest, the status mark otherwise.
  if (row.classList.contains('row')) {
    row.firstElementChild.replaceWith(statusIcon(status));
    for (const [name, state] of Object.entries(ROW_STATE)) row.classList.toggle(state, name === status);
    return;
  }
  row.querySelector('.session__status')?.remove();
  if (!status) return;
  const svg = statusIcon(status);
  svg.classList.add('session__status');
  row.prepend(svg);
}

function drawStatus(chat) {
  chat.tab?.querySelector('.tab__open').firstElementChild.replaceWith(statusIcon(chat.status));
  for (const row of $('groups').querySelectorAll(`[data-session="${chat.id}"]`)) setRowStatus(row, chat.status);
  render();
}

// Moving a tab re-inserts it, which would replay its entrance; is-sorting turns that off for the move.
// The other tabs then slide from where they were, so a drag shows where the tab lands.
function moveTab(move) {
  const tabs = $('tabs');
  const was = new Map([...tabs.children].map((tab) => [tab, tab.getBoundingClientRect().left]));
  tabs.classList.add('is-sorting');
  move();
  tabs.getBoundingClientRect();
  tabs.classList.remove('is-sorting');
  if (matchMedia('(prefers-reduced-motion: reduce)').matches) return;
  for (const [tab, left] of was) {
    const dx = left - tab.getBoundingClientRect().left;
    if (dx) tab.animate([{ translate: `${dx}px 0` }, { translate: '0 0' }], { duration: 160, easing: 'cubic-bezier(0.2, 0, 0, 1)' });
  }
}

function togglePin(chat) {
  chat.pinned = !chat.pinned;
  moveTab(() => {
    const lastPinned = [...$('tabs').querySelectorAll('.tab.is-pinned')].filter((tab) => tab !== chat.tab).pop();
    if (lastPinned) lastPinned.after(chat.tab);
    else $('tabs').prepend(chat.tab);
  });
  chat.tab.classList.toggle('is-pinned', chat.pinned);
  render();
}

let draggedTab = null;

const STATE_LABEL = {
  starting: () => t('chat.state.starting'),
  running: () => t('chat.state.running'),
  exited: (chat) => t('chat.state.exited', { code: chat.exitCode }),
  error: () => t('chat.state.failed'),
};

function tabElement(chat) {
  const tab = document.createElement('div');
  tab.className = 'tab';
  tab.chat = chat; // A handoff in the same tab hands the element to the new chat.
  const open = document.createElement('button');
  open.type = 'button';
  open.className = 'tab__open';
  const label = document.createElement('span');
  label.className = 'tab__label';
  open.append(statusIcon(null), label);
  open.onclick = () => activate(tab.chat.id);
  const close = document.createElement('button');
  close.type = 'button';
  close.className = 'tab__close';
  close.append(icon('x'));
  close.onclick = () => closeChat(tab.chat.id);
  close.dataset.tip = t('tab.close.tip');
  tab.addEventListener('auxclick', (event) => {
    if (event.button !== 1) return;
    event.preventDefault();
    closeChat(tab.chat.id);
  });
  tab.addEventListener('mousedown', (event) => {
    if (event.button === 1) event.preventDefault();
  });
  tab.addEventListener('contextmenu', (event) => {
    event.preventDefault();
    const { chat } = tab;
    openMenu(event.clientX, event.clientY, [
      { label: chat.pinned ? t('tab.unpin') : t('tab.pin'), run: () => togglePin(chat) },
      { label: t('common.close'), run: () => closeChat(chat.id) },
    ], tab);
  });
  tab.draggable = true;
  tab.addEventListener('dragstart', (event) => {
    draggedTab = tab;
    event.dataTransfer.effectAllowed = 'move';
    tab.classList.add('is-dragging');
  });
  tab.addEventListener('dragend', () => {
    tab.classList.remove('is-dragging');
    draggedTab = null;
  });
  // Pinned tabs sort among themselves, the rest after them.
  tab.addEventListener('dragover', (event) => {
    if (!draggedTab || draggedTab === tab || draggedTab.classList.contains('is-pinned') !== tab.classList.contains('is-pinned')) return;
    event.preventDefault();
    // A sliding tab's box is mid-flight, and measuring it would swap the pair back.
    if (tab.getAnimations().length) return;
    const { left, width } = tab.getBoundingClientRect();
    const before = event.clientX < left + width / 2;
    if ((before ? tab.previousElementSibling : tab.nextElementSibling) !== draggedTab) moveTab(() => tab[before ? 'before' : 'after'](draggedTab));
  });
  tab.addEventListener('drop', (event) => event.preventDefault());
  tab.append(open, close);
  return tab;
}

function fadeOut(element) {
  element.classList.add('leaving');
  Promise.allSettled(element.getAnimations().map((animation) => animation.finished)).then(() => element.remove());
}

function render() {
  if (claudeVersion) drawClaudeRestarts();
  saveOpenChats();
  // Tabs persist between renders: rebuilding them would replay the fade-in on every state change.
  for (const chat of chats.values()) {
    chat.name = currentIndex?.sessions?.find((s) => s.id === chat.id)?.title ?? chat.name;
    if (chat.mic) drawMic(chat, chat.state === 'running' || chat.state === 'starting');
    if (chat.id === activeId) drawInfo(chat);
    chat.tab ??= $('tabs').appendChild(tabElement(chat));
    const [open, close] = chat.tab.children;
    const label = open.querySelector('.tab__label');
    summaryTitle(label, 'tabs', chat.name, 'tab');
    open.dataset.tip = [chat.name, [chat.cwd, STATUS_LABEL[chat.status]].filter(Boolean).join(' \u00b7 ')].join('\n');
    open.setAttribute('aria-label', chat.name);
    if (chat.id === activeId) open.setAttribute('aria-current', 'true');
    else open.removeAttribute('aria-current');
    chat.tab.classList.toggle('tab--busy', switchBusy.has(chat.id) || Boolean(chat.pluginRefresh));
    close.setAttribute('aria-label', t('tab.close.label', { name: chat.name }));
    if (chat.editPanel) chat.editPanel.hidden = chat.id !== activeId;
  }

  const chat = chats.get(activeId);
  $('empty').hidden = Boolean(chat);
  $('readout').hidden = !chat && $('record').getAttribute('aria-pressed') !== 'true';
  syncInfoPanel();
  const notice = chat?.error ?? (chat?.pluginRefresh ? t(chat.refreshWhy === 'rules' ? 'rules.restart.when-idle' : 'update.restart.when-idle') : '');
  $('notice').hidden = !notice;
  bindSummary($('notice'), 'errors', notice);
  drawHandoff();
  $('mcp-servers').disabled = $('plugins-open').disabled = !chat;
  $('path').disabled = !chat;
  $('path').querySelector('span').textContent = chat?.cwd ?? '';
  if (!chat) return;
  drawMeters();
}

// Notifications: a stack in a corner of the Deck window. notifications.mjs holds the rules; this draws the stack and feeds it.
const notifications = createNotifications({ storage: localStorage, onChange: () => drawNotifications() });
const notifyStack = $('notify-stack');
const notifyMore = node('button', 'btn toast__more');
notifyMore.type = 'button';
notifyMore.onclick = () => notifications.toggleExpanded();
let notifyNodes = new Map();

function notifyToast(item) {
  const toast = node('div', 'toast');
  const close = node('button', 'btn btn--icon btn--ghost toast__x');
  close.type = 'button';
  close.setAttribute('aria-label', t('notify.close'));
  close.dataset.tip = t('notify.close');
  close.append(icon('x'));
  close.onclick = () => notifications.close(toast.item.id);
  const bar = node('div', 'toast__bar');
  bar.append(node('i'));
  toast.parts = { meta: node('span', 'toast__meta'), close, bar, title: node('b', 'toast__title'), body: node('p', 'toast__body'), acts: node('div', 'toast__acts') };
  const dot = node('span', 'toast__dot');
  dot.setAttribute('aria-hidden', 'true');
  toast.append(dot, toast.parts.title, toast.parts.meta, close, bar, toast.parts.body, toast.parts.acts);
  return toast;
}

// Only what changed is redrawn, so a toast keeps its focus and does not play its entrance again.
function fillToast(toast, item) {
  toast.item = item;
  const sig = JSON.stringify([item.tone, item.title, item.body, item.progress, item.actions.map((action) => action.label)]);
  if (toast.sig === sig) return;
  toast.sig = sig;
  const { meta, close, bar, title, body, acts } = toast.parts;
  toast.className = `toast toast--${item.tone}`;
  title.textContent = item.title;
  body.textContent = item.body;
  body.hidden = !item.body;
  meta.hidden = bar.hidden = !item.progress;
  close.hidden = Boolean(item.progress);
  if (item.progress) {
    meta.textContent = `${item.progress.done} / ${item.progress.total}`;
    bar.firstChild.style.setProperty('--p', item.progress.done / item.progress.total);
  }
  acts.replaceChildren(...item.actions.map((action, index) => {
    const button = node('button', index ? 'btn toast__btn' : 'btn btn--accent toast__btn', action.label);
    button.type = 'button';
    button.onclick = () => {
      const current = toast.item.actions[index];
      if (!current.keep) notifications.close(toast.item.id);
      current.run(button);
    };
    return button;
  }));
}

function drawNotifications() {
  drawUpdateBadge();
  const { items, more, collapsible } = notifications.view();
  notifyStack.dataset.position = readNotifySettings(localStorage).position;
  const shown = new Map();
  for (const item of items) {
    const toast = notifyNodes.get(item.id) ?? notifyToast(item);
    fillToast(toast, item);
    shown.set(item.id, toast);
  }
  notifyNodes = shown;
  notifyMore.textContent = collapsible ? t('notify.fewer') : t('notify.more', { count: more });
  notifyMore.setAttribute('aria-expanded', String(collapsible));
  const list = [...(more || collapsible ? [notifyMore] : []), ...shown.values()];
  for (const element of [...notifyStack.children]) if (!list.includes(element)) element.remove();
  list.forEach((element, index) => {
    if (notifyStack.children[index] !== element) notifyStack.insertBefore(element, notifyStack.children[index] ?? null);
  });
}

// Time stops while the pointer or focus is on the stack and while the window is hidden.
let notifyHeld = false;
const syncNotifyPause = () => notifications.pause(notifyHeld || document.hidden);
const holdNotify = (held) => (event) => {
  if (held || !notifyStack.contains(event.relatedTarget)) notifyHeld = held;
  syncNotifyPause();
};
notifyStack.addEventListener('pointerover', holdNotify(true));
notifyStack.addEventListener('pointerout', holdNotify(false));
notifyStack.addEventListener('focusin', holdNotify(true));
notifyStack.addEventListener('focusout', holdNotify(false));

// A system notification as well, when the window is minimized or not in front and the webview allows it.
const systemNotices = () => typeof Notification !== 'undefined';
function systemNotice(title, body, open) {
  if (!readNotifySettings(localStorage).system || !systemNotices() || Notification.permission !== 'granted') return;
  if (!document.hidden && document.hasFocus()) return;
  try {
    const popup = new Notification(title, { body });
    popup.onclick = () => {
      window.focus();
      open?.();
      popup.close();
    };
  } catch { /* The webview refused it: the in-app notice is still there. */ }
}

// An action is { label, run(button), keep }: its notice closes after it, unless keep is set.
function notify(spec) {
  const id = notifications.show(spec);
  const [first] = spec.actions ?? [];
  if (id !== null) systemNotice(spec.title, spec.body, first && !first.keep ? first.run : undefined);
  return id;
}

// Kind 1: the summaries queue, one notice while it has work.
function syncSummaryNotice() {
  notifications.syncProgress(summaries.progress(), t('notify.summary.title'), t('notify.summary.body', { tokens: TOKENS_PER_TEXT.toLocaleString(currentLanguage()) }));
}

// Kind 2: where the chime plays. Looking at the chat, or the window coming back to it, closes the notice.
function noticeChat(chat, status) {
  notify({
    key: `chat:${chat.id}:${status}`,
    kind: 'chat',
    tone: status === 'waiting' ? 'accent' : 'ok',
    title: t(status === 'waiting' ? 'notify.chat.waiting' : 'notify.chat.done', { name: chat.name }),
    body: chat.cwd ? folderName(chat.cwd) : '',
    actions: [{ label: t('notify.chat.open'), run: () => activate(chat.id) }],
  });
}
function closeChatNotices(id) {
  notifications.closeKey(`chat:${id}:waiting`);
  notifications.closeKey(`chat:${id}:replied`);
}

// Kind 3: failed tasks, delegates and commands in the chat whose details are open. The first read only learns what already failed.
// A notice holds its builder, so a summary that arrives later replaces the reason it shows.
const failureNotices = new Map();
const commandKey = (command) => `${command.shell}:${command.taskId ?? ''}:${command.at}:${command.command}`;
const failedTask = (task) => ['failed', 'timeout', 'changed'].includes(taskState(task));
const failedCommand = (command) => command.status === 'failed' || command.status === 'timeout';
function taskFailure(chat, task) {
  const type = task.key.includes(':agent-') && task.key.endsWith('.jsonl') ? 'subagent' : task.kind === 'run' ? 'run' : 'delegate';
  const title = activityTitle(task);
  const reason = task.failures?.at(-1)?.reason || task.result || '';
  return {
    key: `failed:${chat.id}:${task.key}`,
    kind: 'failed',
    tone: 'bad',
    title: t(`notify.failed.${type === 'run' ? 'command' : type === 'subagent' ? 'task' : 'delegate'}`, { title }),
    body: reason ? summaries.view(task.cause === 'account' ? 'errors' : 'failures', reason) : t('notify.failed.no-reason'),
    actions: [{ label: t('notify.failed.details'), run: () => showFailure(chat.id, task.key) }],
  };
}
function commandFailure(chat, command) {
  return {
    key: `failed:${chat.id}:${commandKey(command)}`,
    kind: 'failed',
    tone: 'bad',
    title: t('notify.failed.command', { title: activityTitle(command) }),
    body: command.exit != null ? t('info.status.exit', { code: command.exit }) : TASK_STATUS.failed,
    actions: [{ label: t('notify.failed.details'), run: () => showFailure(chat.id, commandKey(command)) }],
  };
}
function noticeFailures(chat, tasks, commands) {
  const found = [
    ...tasks.filter(failedTask).map((task) => [task.key, () => taskFailure(chat, task)]),
    ...commands.filter(failedCommand).map((command) => [commandKey(command), () => commandFailure(chat, command)]),
  ];
  const first = !chat.failSeen;
  chat.failSeen ??= new Set();
  for (const [key, build] of found) {
    if (chat.failSeen.has(key)) continue;
    chat.failSeen.add(key);
    if (first) continue;
    const spec = build();
    failureNotices.set(spec.key, build);
    notify(spec);
  }
}
function refreshFailureNotices() {
  for (const [key, build] of failureNotices) {
    if (notifications.has(key)) notifications.show(build());
    else failureNotices.delete(key);
  }
}
// Opens the chat, its details panel and the row's card, waiting for the first read of a panel that was closed.
async function showFailure(chatId, key) {
  if (!chats.has(chatId)) return;
  activate(chatId);
  if (!infoPanelOpen) $('info-toggle').click();
  for (const id of ['info-subagents', 'info-commands']) $(id).open = true;
  const find = () => [...$('info-panel').querySelectorAll('[data-card]')].find((row) => row.dataset.card === key);
  for (let tries = 0; tries < 10; tries++) {
    infoTasksExpanded = infoCommandsExpanded = infoMonitorsExpanded = true;
    drawSubagents(infoTasks, infoCommands);
    drawCommands(infoCommands);
    const row = find();
    if (row) {
      row.scrollIntoView({ block: 'nearest' });
      return openCard(row, true);
    }
    await new Promise((resolve) => setTimeout(resolve, 200));
  }
}

// Kind 4: an update to install, once per build or release.
let noticedUpdate = '';
function noticeUpdate(found) {
  const source = found?.local?.path ?? found?.remote?.url;
  const id = found?.local ? `local:${found.local.built}` : found?.remote?.version;
  if (!source || id === noticedUpdate) return;
  const shown = notify({
    key: `update:${id}`,
    kind: 'update',
    tone: 'ok',
    title: found.local ? t('notify.update.local') : t('notify.update.title', { version: found.remote.version }),
    body: t('notify.update.body'),
    actions: [{ label: t('update.restart-and-update'), keep: true, run: (button) => installUpdate(source, button) }],
  });
  if (shown !== null) noticedUpdate = id;
}

// Kind 5: the primary account changed, or an account reached a limit. The first read of the accounts only learns the state.
const limitedAccounts = new Set();
let accountsKnown = false;
function noticeAccounts(before, after) {
  const known = accountsKnown;
  accountsKnown = true;
  const nameOf = (id) => [...after.accounts, ...after.others].find((account) => account.id === id)?.name ?? id;
  if (known && before.primary && after.primary && before.primary !== after.primary) {
    notify({ key: `account:primary:${after.primary}`, kind: 'account', title: t('notify.account.switched', { name: nameOf(after.primary) }) });
  }
  const limited = new Map();
  for (const account of after.accounts) {
    for (const [label, limit] of accountLimits(account)) {
      if (limit?.pct >= 100) limited.set(`${account.id}:${label}`, [account.name, [label, limit.resetsAt && resetLabel(limit.resetsAt)].filter(Boolean).join(' · ')]);
    }
  }
  for (const account of after.others) {
    if (account.exhaustedUntil && !['errors', 'config'].includes(account.benchReason)) limited.set(`${account.id}:bench`, [account.name, resetLabel(account.exhaustedUntil)]);
  }
  for (const [key, [name, body]] of limited) {
    if (known && !limitedAccounts.has(key)) notify({ key: `account:limit:${key}`, kind: 'account', tone: 'bad', title: t('notify.account.limit', { name }), body });
  }
  limitedAccounts.clear();
  for (const key of limited.keys()) limitedAccounts.add(key);
}

// Settings > Notifications.
function syncNotifySettings() {
  const settings = readNotifySettings(localStorage);
  for (const button of document.querySelectorAll('.notify-pos [data-position]')) button.setAttribute('aria-pressed', String(button.dataset.position === settings.position));
  $('settings-notify-duration').value = String(settings.duration);
  $('settings-notify-max').value = String(settings.max);
  for (const input of document.querySelectorAll('[data-notify-kind]')) input.checked = settings.kinds[input.dataset.notifyKind];
  $('notify-system-row').hidden = !systemNotices();
  $('settings-notify-system').checked = settings.system && systemNotices() && Notification.permission === 'granted';
  $('notify-system-warn').hidden = true;
}
const setNotify = (name, value) => {
  localStorage.setItem(`notify.${name}`, value);
  syncNotifySettings();
  notifications.apply();
  syncSummaryNotice();
};
for (const button of document.querySelectorAll('.notify-pos [data-position]')) button.onclick = () => setNotify('position', button.dataset.position);
$('settings-notify-duration').onchange = (event) => setNotify('duration', event.target.value);
$('settings-notify-max').onchange = (event) => setNotify('max', event.target.value);
for (const input of document.querySelectorAll('[data-notify-kind]')) input.onchange = () => setNotify(`kind.${input.dataset.notifyKind}`, input.checked);
$('settings-notify-system').onchange = async (event) => {
  const toggle = event.target;
  if (toggle.checked && Notification.permission !== 'granted') {
    const answer = await Notification.requestPermission().catch(() => 'denied');
    if (answer !== 'granted') {
      toggle.checked = false;
      $('notify-system-warn').hidden = false;
      return localStorage.setItem('notify.system', false);
    }
  }
  $('notify-system-warn').hidden = true;
  localStorage.setItem('notify.system', toggle.checked);
};

// Summaries: a summarized title keeps the original in its tip, a summarized detail gets a link to it.
// Settings > Providers > Usage > Deck AI features: the model each feature runs on, kept by ai_models.rs. Summaries use AI
// unless this says local, so the queue reads it as its AI switch instead of keeping a second one.
const aiChoices = { summaries: 'local', titles: 'sonnet', ask: 'haiku', mcp: 'haiku' };
let aiFallback = true;
const summaries = createSummaries({
  storage: { getItem: (key) => (key === 'summaries.ai' ? String(aiChoices.summaries !== 'local') : localStorage.getItem(key)) },
  lookup: (items) => window.__TAURI__.core.invoke('summary_lookup', { items }),
  make: (text, mode) => window.__TAURI__.core.invoke('summary_make', { text, mode }),
  onChange: () => drawSummaries(),
  onProgress: syncSummaryNotice,
  onError: (error) => deck.debugLog('ui', `summary failed: ${error}`),
});
const shownInFull = new Set(); // The details the person opened with "Show original".
const boundSummaries = new Map(); // Elements outside the redrawn lists.
let summaryRedraw = 0;
let accountState = { primary: null, accounts: [], others: [] };
let accountsLoading = null;
let accountsError = '';
const WARN_PCT = 80;
const DAY_MS = 86400000;
const resetDay = new Intl.DateTimeFormat('en-US', { weekday: 'short', hour: 'numeric', minute: '2-digit' });
const failureLabels = {
  causes: { account: t('clean.col.account'), env: t('task.cause.environment'), brief: t('task.cause.brief'), code: t('task.cause.code'), frugal: 'Frugal' },
  limit: (time) => t('usage.limit-until', { time }),
  errors: (time) => t('usage.errors-until', { time }),
  config: (time) => t('usage.config-until', { time }),
  benched: (ready, count) => tp('usage.benched-count', count, { ready }),
};
const benchTime = resetDay;
const resetExact = new Intl.DateTimeFormat('en-US', { dateStyle: 'medium', timeStyle: 'short' });
const compact = new Intl.NumberFormat('en-US', { notation: 'compact' });
const usd = new Intl.NumberFormat('en-US', { style: 'currency', currency: 'USD' });

function drawMeter(id, pct, text) {
  const element = $(id);
  element.hidden = pct === null || pct === undefined;
  if (element.hidden) return;
  element.querySelector('meter').value = pct;
  element.querySelector('.measured').textContent = text;
}

// A reading whose window already reset says nothing about the current one.
const liveLimit = (limit) => (limit && (!limit.resetsAt || limit.resetsAt * 1000 > Date.now()) ? limit : null);

function spanText(ms) {
  const minutes = Math.max(1, Math.round(ms / 60000));
  if (minutes < 60) return tp('time.minutes', minutes);
  if (minutes < 1440) {
    const hours = tp('time.hours', Math.floor(minutes / 60));
    return minutes % 60 ? t('time.hours-minutes', { hours, minutes: tp('time.minutes', minutes % 60) }) : hours;
  }
  return t('time.days-hours', { days: tp('time.days', Math.floor(minutes / 1440)), hours: tp('time.hours', Math.floor((minutes % 1440) / 60)) });
}

function resetLabel(resetsAt) {
  const ms = resetsAt * 1000 - Date.now();
  return t('usage.resets', { time: ms < DAY_MS ? t('usage.reset-in', { duration: spanText(ms) }) : resetDay.format(resetsAt * 1000) });
}

const limitTip = (label, limit) => (limit.resetsAt ? t('usage.reset-time', { label, time: resetExact.format(limit.resetsAt * 1000) }) : t('usage.no-reset', { label }));

function node(tag, className, text) {
  const element = document.createElement(tag);
  if (className) element.className = className;
  if (text !== undefined) element.textContent = text;
  return element;
}

function resetNode(tag, className, limit) {
  const element = node(tag, className, limit.resetsAt ? resetLabel(limit.resetsAt) : '');
  if (limit.resetsAt) element.dataset.reset = limit.resetsAt;
  return element;
}

// The `.empty` pattern for a panel's loading, empty and error states; an error passes retry to get a Retry button.
function emptyState(text, retry, retryLabel = t('common.retry')) {
  const box = node('div', 'empty');
  box.append(node('p', '', text));
  if (retry) {
    const button = node('button', 'btn', retryLabel);
    button.type = 'button';
    button.onclick = retry;
    box.append(button);
  }
  return box;
}

// The loading state of a list or panel: the same box as an empty one, with a spinner.
function loadingState(text = t('common.loading')) {
  const box = emptyState(text);
  box.setAttribute('role', 'status');
  box.firstChild.classList.add('is-loading');
  return box;
}

function usageMeter(label, limit) {
  const meter = Object.assign(node('meter'), { min: 0, max: 100, low: 60, high: 80, optimum: 0, value: limit.pct });
  meter.setAttribute('aria-label', t('usage.meter.used', { label }));
  return meter;
}

function askRename(account) {
  ask({
    title: t('account.rename.title'),
    text: t('account.rename.hint'),
    value: account.name,
    action: t('common.rename'),
    run: (name) => deck.renameAccount(account.id, name),
  });
}

function accountName(account, details) {
  const button = node('button', 'btn btn--ghost account__name', account.name);
  button.type = 'button';
  button.dataset.tip = [account.email, ...details, t('account.rename.tip')].filter(Boolean).join('\n');
  button.onclick = () => askRename(account);
  return button;
}

function report(result) {
  if (!result?.error) return;
  ask({ title: t('clean.col.account'), text: result.error, action: t('common.close'), run: () => {} });
  bindSummary($('ask-text'), 'errors', result.error);
}

// Voice: the dock's mic records here, whisper.cpp transcribes in the main process, and the text lands at the cursor unsent.
const VOICE_RATE = 16000;
const voiceMode = () => localStorage.getItem('voiceMode') ?? 'off';
const voiceModel = () => localStorage.getItem('voiceModel') ?? 'medium';
const voiceLanguage = () => localStorage.getItem('voiceLanguage') ?? 'en';
const voiceDevice = () => localStorage.getItem('voiceDevice');
// Answered from Settings, so WebView2 never shows its own permission prompt.
const allowsMic = () => localStorage.getItem('allowMic') !== 'false';
const allowsClipboard = () => localStorage.getItem('allowClipboard') !== 'false';
const applyPermissions = () => deck.setPermissions(allowsMic(), allowsClipboard());
applyPermissions();
// tokens.css derives every accent shade from --accent-hue, --accent-l and --accent-c, so a new color repaints the app at once;
// terminals keep their own copy. Each entry is [name, hue, lightness, chroma]; the hue is what is saved, so it must be unique.
const ACCENTS = [
  [t('settings.appearance.accent.rose'), 12.5],
  [t('settings.appearance.accent.deep-red'), 25, '70%', 0.18],
  [t('settings.appearance.accent.red'), 35],
  [t('settings.appearance.accent.orange'), 57.5],
  [t('settings.appearance.accent.yellow'), 80],
  [t('settings.appearance.accent.lime'), 102.5],
  [t('settings.appearance.accent.chartreuse'), 125],
  [t('settings.appearance.accent.green'), 147.5],
  [t('settings.appearance.accent.emerald'), 170],
  [t('settings.appearance.accent.teal'), 192.5],
  [t('settings.appearance.accent.cyan'), 215],
  [t('settings.appearance.accent.sky'), 237.5],
  [t('settings.appearance.accent.blue'), 260],
  [t('settings.appearance.accent.deep-indigo'), 270, '68%', 0.17],
  [t('settings.appearance.accent.indigo'), 282.5],
  [t('settings.appearance.accent.violet'), 305],
  [t('settings.appearance.accent.magenta'), 327.5],
  [t('settings.appearance.accent.deep-magenta'), 335, '70%', 0.22],
  [t('settings.appearance.accent.pink'), 350],
  [t('settings.appearance.accent.slate'), 250, '76%', 0.025],
];
const savedAccent = () => ACCENTS.find(([, hue]) => String(hue) === localStorage.getItem('accentHue'));
const accentHue = () => savedAccent()?.[1] ?? 80;
const applyAccent = () => {
  const [, hue = 80, lightness = '82%', chroma = 0.15] = savedAccent() ?? [];
  document.documentElement.style.setProperty('--accent-hue', hue);
  document.documentElement.style.setProperty('--accent-l', lightness);
  document.documentElement.style.setProperty('--accent-c', chroma);
  for (const chat of chats.values()) chat.term.options.theme = { ...chat.term.options.theme, selectionBackground: token('--color-accent-soft') };
};
applyAccent();
const decimal = new Intl.NumberFormat('en-US', { maximumFractionDigits: 1 });
const sizeText = (bytes, unit = 1000) => (bytes >= unit ** 3 ? t('voice.size-gb', { size: decimal.format(bytes / unit ** 3) }) : t('voice.size-mb', { size: decimal.format(bytes / unit ** 2) }));
const voiceError = (text) => ask({ title: t('settings.voice.title'), text, action: t('common.close'), run: () => {} });
let recording = null;
let downloadingFor = null;
// Whether the chosen local model is on disk; null until checked or when local dictation is off.
let voiceReady = null;

async function checkVoice() {
  deck.setVoiceMode(voiceMode());
  const status = voiceMode() === 'local' ? await deck.voiceStatus(voiceModel()) : null;
  voiceReady = status ? !status.error && status.needs === 0 : null;
  for (const chat of chats.values()) drawChat(chat);
}

function setVoice(chat, state, percent) {
  chat.voice = state;
  chat.voicePercent = percent;
  drawChat(chat);
  const mic = chat.editPanel?.querySelector('.editor__mic');
  if (!mic) return;
  mic.setAttribute('aria-pressed', String(state === 'listening' && recording?.area?.form === chat.editPanel));
  mic.disabled = Boolean(state) && state !== 'listening';
}

deck.onVoiceProgress((received, total) => {
  if (downloadingFor) setVoice(downloadingFor, 'downloading', Math.floor((received / total) * 100));
});

// Claude Code records while Space is held, and a terminal sends a held key as repeated presses (checked with 2.1.322).
const HOLD_MS = 30;

// Opens the microphone and draws its live spectrum on the chat's voice control while it records.
async function openMic(chat) {
  const stream = await navigator.mediaDevices.getUserMedia({ audio: { deviceId: voiceDevice() ? { exact: voiceDevice() } : undefined, channelCount: 1, echoCancellation: true, noiseSuppression: true } });
  const context = new AudioContext({ sampleRate: VOICE_RATE });
  const source = context.createMediaStreamSource(stream);
  // The live spectrum: 128 bins of 62.5 Hz at 16 kHz, and speech lives in the first 64 (up to 4 kHz).
  const analyser = context.createAnalyser();
  analyser.fftSize = 256;
  analyser.smoothingTimeConstant = 0.6;
  source.connect(analyser);
  const bins = new Uint8Array(analyser.frequencyBinCount);
  const wave = chat.mic.querySelector('.term-mic__wave');
  const paint = wave.getContext('2d');
  const BARS = 16;
  const meter = () => {
    paint.clearRect(0, 0, wave.width, wave.height);
    if (recording?.context !== context) return;
    analyser.getByteFrequencyData(bins);
    paint.fillStyle = getComputedStyle(wave).color;
    const slot = wave.width / BARS;
    for (let bar = 0; bar < BARS; bar++) {
      const peak = Math.max(...bins.subarray(bar * 4, bar * 4 + 4));
      const height = Math.max(4, (peak / 255) * wave.height);
      paint.fillRect(bar * slot + 2, (wave.height - height) / 2, slot - 4, height);
    }
    requestAnimationFrame(meter);
  };
  requestAnimationFrame(meter);
  return { stream, context, source };
}

async function holdToTalk(chat) {
  if (!chat.voiceOn) {
    const result = await switchChatProcess(chat, { id: chat.id, accountId: chat.account, cols: chat.cols, rows: chat.rows, bypass: chat.bypassOn, admin: chat.adminOn });
    if (result.stopped) chat.state = 'error';
    if (result.error) chat.error = result.error;
    if (result.stopped || result.error) render();
    if (result.error && !result.stopped) setTimeout(() => {
      if (chat.error !== result.error) return;
      chat.error = null;
      render();
    }, 5000);
    return;
  }
  let mic = {};
  try {
    mic = await openMic(chat);
  } catch {} // Only the spectrum needs it: Claude Code records on its own.
  recording = { chat, stream: mic.stream, context: mic.context, hold: setInterval(() => deck.input(chat.id, ' '), HOLD_MS) };
  setVoice(chat, 'listening');
}

// Claude Code reads the prompt file back and redraws before it takes the held Space.
const EDIT_SETTLE_MS = 500;

// area: the Ctrl+G panel's text, which takes local dictation in place of the terminal.
async function toggleDictation(chat, area) {
  if (recording) return stopDictation();
  if (chat.voice) return;
  if (voiceMode() === 'anthropic') {
    if (!area) return holdToTalk(chat);
    // Claude Code waits on this editor, so the text goes back to its prompt and the dictation follows it there.
    area.form.requestSubmit();
    return setTimeout(() => holdToTalk(chat), EDIT_SETTLE_MS);
  }
  const model = voiceModel();
  const status = await deck.voiceStatus(model);
  if (status.error) return voiceError(status.error);
  if (status.needs > 0) {
    const size = sizeText(status.needs);
    const message = status.cli
      ? t('voice.download.model', { model, size })
      : t('voice.download.files', { model, size });
    if (!await askConfirm(t('voice.download.title'), message, t('voice.download.action'))) return;
    downloadingFor = chat;
    setVoice(chat, 'downloading');
    const result = await deck.voicePrepare(model);
    downloadingFor = null;
    setVoice(chat, null);
    checkVoice();
    if (result.error) return voiceError(result.error);
  }
  try {
    const { stream, context, source } = await openMic(chat);
    // frugal: ScriptProcessorNode is deprecated; an AudioWorklet module from 'self' is the upgrade.
    const processor = context.createScriptProcessor(4096, 1, 1);
    const chunks = [];
    processor.onaudioprocess = (event) => chunks.push(new Float32Array(event.inputBuffer.getChannelData(0)));
    source.connect(processor);
    processor.connect(context.destination);
    recording = { chat, stream, context, chunks, area };
    setVoice(chat, 'listening');
  } catch (error) {
    voiceError(t('voice.mic-unavailable', { error: error.message }));
  }
}

async function stopDictation() {
  const { chat, stream, context, chunks, hold, area } = recording;
  recording = null;
  clearInterval(hold);
  for (const track of stream?.getTracks() ?? []) track.stop();
  await context?.close();
  // Claude Code transcribes once the spaces stop, and types the text into its prompt.
  if (hold) {
    setVoice(chat, null);
    return chat.term.focus();
  }
  const samples = trimSilence(joinChunks(chunks), VOICE_RATE);
  if (!samples.length) {
    setVoice(chat, null);
    return voiceError(t('voice.no-speech'));
  }
  setVoice(chat, 'transcribing');
  const result = await deck.voiceTranscribe({ audio: encodeWav(samples, VOICE_RATE), model: voiceModel(), language: voiceLanguage() });
  setVoice(chat, null);
  if (result.error) return voiceError(result.error);
  if (!result.text || !chats.has(chat.id)) return;
  if (area?.isConnected) {
    area.focus();
    insertText(area, result.text);
  } else {
    chat.term.paste(result.text);
    chat.term.focus();
  }
}

function showVoiceOptions() {
  for (const row of document.querySelectorAll('.settings__voice')) row.hidden = voiceMode() !== 'local';
}

async function confirmAccountAction(title, message, action, run) {
  const usage = $('usage');
  const reopen = usage.matches(':popover-open');
  const confirmed = await askConfirm(title, message, action, true);
  if (reopen) usage.showPopover();
  if (confirmed) report(await run());
}

// Free OpenCode models and API keys have no sign-in.
const freeModel = (model) => /[-:]free$/.test(model);
const delegateSignsIn = (account) => {
  const models = account.models?.length ? account.models : [account.model ?? ''];
  return !keyKind(account.kind) && !(account.kind === 'opencode' && models.every(freeModel));
};

// Claude accounts sign in, sign out and delete their config folder; delegates sign in again when logged out and are removed from frugal.
function accountMenu(account, opener) {
  if (account.kind === HIGGSFIELD) return [
    { label: t('account.key.change'), run: () => changeKey(account, opener) },
    { separator: true },
    { label: t('account.key.delete.action'), danger: true, run: () => confirmAccountAction(
      t('account.key.delete.title', { name: account.name }),
      t('account.key.delete.text'),
      t('account.key.delete.action'),
      async () => { await deck.higgsfieldDeleteKey(); setAccounts(await deck.getAccounts()); },
    ) },
  ];
  const items = [{ label: t('account.rename.menu'), run: () => askRename(account) }];
  if ('kind' in account) {
    if (!account.signedIn && ACCOUNT_KINDS.has(account.kind) && delegateSignsIn(account)) items.push({ label: t('account.steps.sign-in'), run: () => signInAccount(account, opener) });
    if (account.capsApply === 'ok') items.push({ label: t('account.limits.menu'), run: () => askLimits(account, opener) });
    if (keyKind(account.kind)) items.push({ label: t('account.key.change'), run: () => changeKey(account, opener) }, { label: t('account.spend.menu'), run: () => askSpend(account, opener) });
    if (account.kind === 'opencode') items.push({ label: t('account.models.view'), run: () => askModels(account, opener) });
    items.push({ separator: true }, { label: t('account.remove.action'), danger: true, run: () => confirmAccountAction(
      t('account.remove.title', { name: account.name }),
      t('account.remove.text'),
      t('account.remove.action'),
      () => removeDelegate(account),
    ) });
    return items;
  }
  if (account.signedIn === false) items.push({ label: t('account.steps.sign-in'), run: () => signInAccount(account, opener) });
  else if (account.signedIn) items.push({ label: t('account.sign-out.action'), run: () => confirmAccountAction(
    t('account.sign-out.title', { name: account.name }),
    t(account.id === 'main' ? 'account.sign-out.main' : 'account.sign-out.text'),
    t('account.sign-out.action'),
    () => deck.logout(account.id),
  ) });
  if (account.capsApply === 'ok') items.push({ label: t('account.limits.menu'), run: () => askLimits(account, opener) });
  if (account.configDir && account.id !== 'main') items.push({ separator: true }, { label: t('account.delete.action'), danger: true, run: () => confirmAccountAction(
    t('account.delete.title', { name: account.name }),
    t('account.delete.text', { folder: account.configDir }),
    t('account.delete.action'),
    () => deck.removeAccount(account.id),
  ) });
  return items;
}

// The menu opens from the more button or a right-click anywhere on the account, over the panel, which stays open.
function withMenu(target, account) {
  const button = moreButton(account.name, () => accountMenu(account, button));
  button.classList.replace('group__new', 'account__more');
  button.classList.toggle('btn--ghost', target.classList.contains('acct'));
  button.dataset.account = account.id;
  target.oncontextmenu = (event) => {
    event.preventDefault();
    openMenu(event.clientX, event.clientY, accountMenu(account, button), target);
  };
  return button;
}

// What the panel says under a name: that there is no login, and a warning when another account shares it. The email is in the name's tooltip.
function loginLines(account) {
  const lines = account.signedIn ? [] : [node('span', 'account__email', t('account.signed-out'))];
  if (account.sameLogin.length) lines.push(node('span', 'account__detail is-warn', t('account.same-sign-in', { names: account.sameLogin.join(', ') })));
  return lines;
}

const accountLimits = (account) => [
  [t('usage.five-hour'), liveLimit(account.limits?.fiveHour)],
  [t('usage.weekly'), liveLimit(account.limits?.sevenDay)],
];

// One limit as a label, its reset and percent on a line, with a full-width bar under them.
function limitRow(label, limit) {
  const row = node('div', 'limit');
  row.dataset.tip = limitTip(label, limit);
  const used = node('span', 'limit__pct', t('common.percent', { percent: Math.round(limit.pct) }));
  used.classList.toggle('is-warn', limit.pct >= WARN_PCT);
  row.append(node('span', 'limit__label', label), resetNode('span', 'limit__reset', limit), used, usageMeter(label, limit));
  return row;
}

// The slider and the number mirror each other; the Limits dialog saves the number.
function capControl(account, field, label) {
  const value = account.caps?.[field] ?? 100;
  const row = node('label', 'cap');
  const slider = Object.assign(node('input'), { type: 'range', min: 0, max: 100, step: 5, value });
  slider.setAttribute('aria-label', label);
  const number = Object.assign(node('input'), { type: 'number', min: 0, max: 100, step: 5, value, name: field, required: true });
  number.setAttribute('aria-label', label);
  slider.oninput = () => { number.value = slider.value; };
  number.oninput = () => { slider.value = number.value; };
  row.append(node('span', 'cap__label', label), slider, number);
  return row;
}

const limitsDialog = $('limits-dialog');
let limitsFor = null;

function askLimits(account, opener) {
  limitsFor = { account, opener, reopen: $('usage').matches(':popover-open') };
  $('limits-title').textContent = t('account.limits.title', { name: account.name });
  $('limits-error').textContent = '';
  $('limits-caps').replaceChildren(capControl(account, 'fiveHour', t('usage.max-five-hour')), capControl(account, 'sevenDay', t('usage.max-weekly')));
  limitsDialog.showModal();
}

$('limits-form').onsubmit = async (event) => {
  event.preventDefault();
  const { account } = limitsFor;
  const { fiveHour, sevenDay } = event.target.elements;
  const caps = { fiveHour: Number(fiveHour.value), sevenDay: Number(sevenDay.value) };
  const save = $('limits-save');
  save.disabled = true;
  save.setAttribute('aria-busy', 'true');
  try {
    for (const [field, value] of Object.entries(caps)) await deck.setAccountCap(account.id, field, value);
    limitsDialog.close();
    const text = t('account.limits.saved', { name: account.name });
    if (settingsDialog.open) showStatus('accounts-status', text);
    else showUndo(text, () => { for (const field of Object.keys(caps)) deck.setAccountCap(account.id, field, account.caps?.[field] ?? 100); });
  } catch (error) {
    $('limits-error').textContent = t('account.limits.error', { error });
  } finally {
    save.disabled = false;
    save.removeAttribute('aria-busy');
  }
};
$('limits-cancel').onclick = () => limitsDialog.close();
// The panel redraws on every status line, so focus goes back to the same account's More button if the first one is gone.
limitsDialog.addEventListener('close', () => {
  const { account, opener, reopen } = limitsFor;
  if (reopen && !$('usage').matches(':popover-open')) $('usage').showPopover();
  const panel = settingsDialog.open ? settingsDialog : $('usage');
  (opener.isConnected ? opener : panel.querySelector(`.account__more[data-account="${CSS.escape(account.id)}"]`))?.focus();
});

// The first local day of the spend period, as frugal writes spend.since: YYYY-MM-DD.
function periodStart(period, now = new Date()) {
  const day = new Date(now.getFullYear(), now.getMonth(), now.getDate());
  if (period === 'week') day.setDate(day.getDate() - (day.getDay() + 6) % 7);
  else if (period === 'month') day.setDate(1);
  else if (period === 'quarter') day.setMonth(day.getMonth() - day.getMonth() % 3, 1);
  else if (period === 'year') day.setMonth(0, 1);
  const pad = (n) => String(n).padStart(2, '0');
  return `${day.getFullYear()}-${pad(day.getMonth() + 1)}-${pad(day.getDate())}`;
}

// An API key's spend this period as a limit row: against its spend limit with a bar, or the amount alone. Spend from an earlier period counts as none.
function spendRow(account) {
  const period = account.spendPeriod ?? 'month';
  const spent = account.spend?.since === periodStart(period) ? Number(account.spend.usd) || 0 : 0;
  const label = t('account.spend.label');
  const row = node('div', 'limit');
  if (typeof account.spendLimit !== 'number') {
    row.append(node('span', 'limit__label', label), node('span', 'limit__reset', t(`account.spend.this.${period}`, { spent: usd.format(spent) })));
    return row;
  }
  const pct = account.spendLimit > 0 ? Math.min(100, (spent / account.spendLimit) * 100) : 100;
  const used = node('span', 'limit__pct', t('common.percent', { percent: Math.round(pct) }));
  used.classList.toggle('is-warn', pct >= WARN_PCT);
  row.append(node('span', 'limit__label', label),
    node('span', 'limit__reset', t(`account.spend.of.${period}`, { spent: usd.format(spent), limit: usd.format(account.spendLimit) })),
    used, usageMeter(label, { pct }));
  return row;
}

const spendDialog = $('spend-dialog');
let spendFor = null;

function askSpend(account, opener) {
  spendFor = { account, opener };
  $('spend-title').textContent = t('account.spend.title', { name: account.name });
  $('spend-error').textContent = '';
  $('spend-amount').value = account.spendLimit ?? '';
  $('spend-period').value = account.spendPeriod ?? 'month';
  $('spend-remove').disabled = typeof account.spendLimit !== 'number';
  spendDialog.showModal();
}

// Saving or removing the limit shows at once in the account's spend row.
async function saveSpend(args, button) {
  const { account } = spendFor;
  button.disabled = true;
  button.setAttribute('aria-busy', 'true');
  try {
    const result = await deck.accountCli(['limit', account.id, ...args]);
    if (result.code !== 0) throw new Error(result.last || t('account.error.command-exit', { code: result.code }));
    spendDialog.close();
    setAccounts(await deck.getAccounts());
  } catch (error) {
    $('spend-error').textContent = t('account.spend.error', { error: error?.message ?? String(error) });
  } finally {
    button.disabled = false;
    button.removeAttribute('aria-busy');
  }
}

$('spend-form').onsubmit = (event) => {
  event.preventDefault();
  saveSpend([$('spend-amount').value.trim(), $('spend-period').value], $('spend-save'));
};
$('spend-remove').onclick = () => saveSpend(['off'], $('spend-remove'));
$('spend-cancel').onclick = () => spendDialog.close();
spendDialog.addEventListener('close', () => {
  const { account, opener } = spendFor;
  (opener.isConnected ? opener : settingsDialog.querySelector(`.account__more[data-account="${CSS.escape(account.id)}"]`))?.focus();
});

// Model ids as [provider, names] pairs in the order the providers first appear.
function groupModels(models) {
  const groups = new Map();
  for (const model of models) {
    const [provider, ...rest] = model.split('/');
    if (!groups.has(provider)) groups.set(provider, []);
    groups.get(provider).push(rest.join('/'));
  }
  return groups;
}

// The last list `opencode models` returned, shared by the pickers and the accounts list; null until one succeeds.
let opencodeListed = null;
let opencodeListing = null;
let opencodeAsked = false;

function listOpencodeModels(force = false) {
  if (!force && opencodeListed) return Promise.resolve(opencodeListed);
  if (!force && opencodeListing) return opencodeListing;
  opencodeAsked = true;
  opencodeListing = deck.opencodeModels(force)
    .then((models) => { opencodeListed = models; drawAccounts(); return models; })
    .finally(() => { opencodeListing = null; });
  return opencodeListing;
}


// A model's data policy badge and benchmark score, where the catalog knows them.
function modelFacts(id) {
  const { policy, benchmark } = catalog.models[id] ?? {};
  const facts = policy ? [node('span', `tag ${policy === 'trains' ? 'tag--warn' : 'tag--cause'}`, t(`account.models.policy.${policy}`))] : [];
  if (benchmark) {
    const link = Object.assign(node('a', 'model-score', t('common.label-value', { label: benchmark.name, value: benchmark.score })), { href: benchmark.source });
    link.dataset.tip = benchmark.source;
    link.onclick = (event) => { event.preventDefault(); openLink(benchmark.source); };
    facts.push(link);
  }
  return facts;
}

// The models the installed OpenCode lists, as checkboxes grouped by provider with a filter. The first one picked is the account's default.
// The backend lists them on start() and again on Refresh, so the picker only shows loading, error and the list.
function modelPicker(root) {
  const picked = new Set();
  let error = '';
  let loading = false;
  let disabled = false;
  const filter = Object.assign(node('input'), { type: 'search', autocomplete: 'off', spellcheck: false, placeholder: t('account.models.filter') });
  filter.setAttribute('aria-label', t('account.models.filter'));
  const filterField = node('label', 'organize__field');
  filterField.append(filter);
  const refresh = node('button', 'btn', t('account.models.refresh'));
  refresh.type = 'button';
  const list = node('div', 'models__list');
  list.setAttribute('role', 'group');
  list.setAttribute('aria-label', t('account.models.label'));
  const bar = node('div', 'models__bar');
  bar.append(filterField, refresh);
  const asOf = new Date(`${catalog.asOf}T00:00`).toLocaleDateString(currentLanguage(), { dateStyle: 'medium' });
  const sources = node('p', 'models__hint', t('account.models.sources', { date: asOf }));
  root.replaceChildren(node('span', 'models__label', t('account.models.label')), bar, list, node('p', 'models__hint', t('account.models.hint')), sources);
  root.classList.add('models');

  function draw() {
    refresh.disabled = loading || disabled;
    refresh.toggleAttribute('aria-busy', loading);
    if (loading) return list.replaceChildren(loadingState());
    if (error) return list.replaceChildren(emptyState(error, () => load(false)));
    const query = filter.value.trim().toLowerCase();
    const shown = [...new Set([...(opencodeListed ?? []), ...picked])].filter((model) => model.toLowerCase().includes(query));
    if (!shown.length) return list.replaceChildren(emptyState(t(query ? 'account.models.no-match' : 'account.models.empty')));
    list.replaceChildren(...[...groupModels(shown)].map(([provider, names]) => {
      const group = node('div', 'models__group');
      group.setAttribute('role', 'group');
      group.setAttribute('aria-label', provider);
      group.append(node('span', 'models__provider', provider));
      const ids = names.map((name) => `${provider}/${name}`);
      for (const id of provider === 'opencode' ? sortByScore(ids) : ids) {
        const name = id.slice(provider.length + 1);
        const row = node('label', 'organize__check');
        const box = Object.assign(node('input'), { type: 'checkbox', checked: picked.has(id), disabled });
        box.onchange = () => { box.checked ? picked.add(id) : picked.delete(id); };
        row.append(box, node('span', '', name));
        const line = node('div', 'model-line');
        line.append(row, ...(provider === 'opencode' ? modelFacts(id) : []));
        group.append(line);
      }
      return group;
    }));
  }

  async function load(force) {
    loading = true;
    error = '';
    draw();
    try { await listOpencodeModels(force); } catch (cause) { error = t('account.models.error', { error: cause?.message ?? String(cause) }); }
    loading = false;
    draw();
  }

  refresh.onclick = () => load(true);
  filter.oninput = draw;
  draw();
  return {
    start() {
      if (loading) return;
      if (!opencodeListed) { if (!error) load(false); } else if (error) { error = ''; draw(); }
    },
    selected: () => [...picked],
    // Replaces the selection and clears the filter; the fetched list stays.
    reset(selection = []) { picked.clear(); selection.forEach((model) => picked.add(model)); filter.value = ''; draw(); },
    setDisabled(value) { if (disabled !== value) { disabled = value; draw(); } },
  };
}

const modelsDialog = $('models-dialog');
let modelsFor = null;

// The dialog edits a draft: a removed model stays in the list, struck through, until Save, so Undo puts it back where it was.
function drawModelsDraft() {
  const { draft } = modelsFor;
  const gone = new Set(unavailableModels(draft.map((entry) => entry.id), opencodeListed));
  $('models-list').replaceChildren(...draft.map((entry) => {
    // As the preview's models dialog: a model removed from the draft is .is-gone; one OpenCode no longer offers is .is-stale.
    const item = node('li');
    item.classList.toggle('is-gone', entry.removed);
    const name = shortModel(entry.id);
    const label = t(entry.removed ? 'account.models.undo-remove' : 'account.models.remove', { name });
    const toggle = node('button', 'btn btn--icon btn--ghost');
    toggle.type = 'button';
    toggle.dataset.tip = label;
    toggle.setAttribute('aria-label', label);
    const mark = icon(entry.removed ? 'undo' : 'trash');
    mark.classList.add('icon--sm');
    toggle.append(mark);
    toggle.onclick = () => { entry.removed = !entry.removed; drawModelsDraft(); $('models-list').children[draft.indexOf(entry)].querySelector('button').focus(); };
    const facts = node('small');
    facts.append(...modelFacts(entry.id));
    item.append(node('span', gone.has(entry.id) ? 'is-stale' : '', name), facts, toggle);
    if (gone.has(entry.id)) item.dataset.tip = t('account.models.gone');
    return item;
  }));
  const taken = new Set(draft.map((entry) => entry.id));
  const select = $('models-new');
  select.replaceChildren(...[...groupModels((opencodeListed ?? []).filter((id) => !taken.has(id)))].map(([provider, names]) => {
    const group = node('optgroup');
    group.label = provider;
    const ids = names.map((name) => `${provider}/${name}`);
    group.append(...(provider === 'opencode' ? sortByScore(ids) : ids).map((id) => new Option(id.slice(provider.length + 1), id)));
    return group;
  }));
  $('models-add').disabled = select.disabled = !select.options.length;
}

async function loadModelsList(force = false) {
  const { draft } = modelsFor;
  drawState($('models-state'), t('common.loading'), false);
  try {
    await listOpencodeModels(force);
    drawState($('models-state'), opencodeListed?.length ? '' : t('account.models.empty'), false);
  } catch (cause) {
    drawState($('models-state'), t('account.models.error', { error: cause?.message ?? String(cause) }), true);
  }
  if (modelsFor?.draft === draft) drawModelsDraft();
}

function askModels(account, opener) {
  modelsFor = { account, opener, draft: (account.models ?? []).map((id) => ({ id, removed: false })) };
  $('models-title').textContent = t('account.models.title', { name: account.name });
  $('models-error').textContent = '';
  drawModelsDraft();
  modelsDialog.showModal();
  loadModelsList();
}

$('models-state').querySelector('button').onclick = () => loadModelsList(true);
$('models-add').onclick = () => {
  modelsFor.draft.push({ id: $('models-new').value, removed: false });
  drawModelsDraft();
  $('models-new').focus();
};

$('models-form').onsubmit = async (event) => {
  if (event.submitter?.value === 'cancel') return; // Close and Cancel let the dialog close without saving.
  event.preventDefault();
  const models = modelsFor.draft.filter((entry) => !entry.removed).map((entry) => entry.id);
  if (!models.length) { $('models-error').textContent = t('account.models.required'); return; }
  const button = $('models-save');
  button.disabled = true;
  button.setAttribute('aria-busy', 'true');
  try {
    await deck.setAccountModels(modelsFor.account.id, models);
    modelsDialog.close();
    setAccounts(await deck.getAccounts());
  } catch (error) {
    $('models-error').textContent = t('account.models.save-error', { error: error?.message ?? String(error) });
  } finally {
    button.disabled = false;
    button.removeAttribute('aria-busy');
  }
};
modelsDialog.addEventListener('close', () => {
  const { account, opener } = modelsFor;
  (opener.isConnected ? opener : settingsDialog.querySelector(`.account__more[data-account="${CSS.escape(account.id)}"]`))?.focus();
});

function useButton(account, label = t('account.use')) {
  const button = node('button', 'btn', label);
  button.type = 'button';
  button.dataset.tip = switchable(account).length ? t('account.use.restart-tip') : t('account.use.new-tip');
  button.onclick = () => useAccount(account);
  return button;
}

// frugal: blocks are redrawn on every status line, so keyboard focus on Use is lost when a reading arrives.
function accountBlock(account, featured) {
  const block = node('section', 'account');
  const head = node('div', 'row');
  const main = node('div', 'row__main');
  const controls = node('div', 'row__controls');
  const age = account.limits?.at ? t('account.read-ago', { duration: spanText(Date.now() - account.limits.at) }) : '';
  main.append(accountName(account, [account.configDir, featured ? '' : age]));
  if (account.id === accountState.primary) controls.append(node('span', 'tag tag--primary', t('account.primary')));
  if (account.signedIn && (!featured || switchable(account).length)) controls.append(useButton(account));
  controls.append(withMenu(block, account));
  head.append(main, controls);
  block.append(head, ...loginLines(account));
  const limits = accountLimits(account).filter(([, limit]) => limit);
  if (limits.length) block.append(...limits.map(([label, limit]) => limitRow(label, limit)));
  else if (!accountsLoading && !accountsError) {
    const message = account.signedIn
      ? t('account.no-reading.signed-in')
      : t('account.no-reading.signed-out');
    block.append(node('p', 'empty account__detail', message));
  }
  return block;
}

function delegateSummary(delegates) {
  const benched = delegates.filter((delegate) => delegate.exhaustedUntil);
  const ready = tp('usage.ready-count', delegates.length - benched.length);
  return benched.some((delegate) => delegate.benchReason === 'errors' || delegate.benchReason === 'config')
    ? failureLabels.benched(ready, benched.length)
    : benched.length ? tp('usage.at-limit-count', benched.length, { ready }) : ready;
}

function delegateState(other) {
  let state = t('account.steps.ready');
  if (other.exhaustedUntil) {
    const until = other.exhaustedUntil * 1000;
    const reason = other.benchReason;
    state = reason === 'limit' || reason === 'errors' || reason === 'config'
      ? failureLabels[reason](benchTime.format(until))
      : t('usage.until', { time: resetDay.format(until) });
  }
  return other.usedToday ? tp('usage.used-today', other.usedToday, { state }) : state;
}

// The muted line under a Claude account: no sign-in, a shared sign-in, today's delegated work, or a missing reading.
function claudeNotes(account) {
  const notes = account.signedIn ? [] : [t('account.signed-out')];
  if (account.sameLogin.length) notes.push(node('span', 'is-warn', t('account.same-sign-in', { names: account.sameLogin.join(', ') })));
  if (account.usedToday) notes.push(tp('account.delegated-today', account.usedToday));
  if (!accountLimits(account).some(([, limit]) => limit) && !accountsLoading && !accountsError) {
    notes.push(t(account.signedIn ? 'account.no-reading.signed-in' : 'account.no-reading.signed-out'));
  }
  return notes;
}

// How an account stands, as a dot colour, a short label and the full text for its tooltip.
function accountStatus(account, supported, defaultGone) {
  if (!supported) return ['bad', t('account.status.attention'), t('account.unsupported')];
  if (keyKind(account.kind) && account.needsLogin) return ['bad', t('account.status.invalid'), t('account.key.invalid-note')];
  if (!account.signedIn) return ['warn', t('account.signed-out')];
  if (defaultGone) return ['warn', t('account.status.attention'), t('account.models.default-gone')];
  if (trainingBlocked(account)) return ['bad', t('account.status.blocked'), t('account.training-blocked')];
  if (account.exhaustedUntil) return ['warn', t('account.status.limit'), delegateState(account)];
  return ['ok', t('account.steps.ready'), 'kind' in account ? delegateState(account) : ''];
}

// A limit as a preview line: its label, reset, percent and a thin bar. A window with no reading, or one that has already reset, is 0% until it is used.
function limitLine(label, limit) {
  const pct = Math.min(100, Math.round(limit?.pct ?? 0));
  const line = node('div', 'lim2');
  line.classList.toggle('is-high', pct >= WARN_PCT);
  line.style.setProperty('--v', `${pct}%`);
  line.dataset.tip = limitTip(label, limit ?? {});
  line.append(node('span', '', label), limit?.resetsAt ? resetNode('small', '', limit) : node('small', '', t('usage.resets-when-used')), node('b', '', t('common.percent', { percent: pct })), node('i'));
  return line;
}

// An API key's spend this period as a line: against its spend limit with a bar, or the amount alone. Spend from an earlier period counts as none.
function spendLine(account) {
  const period = account.spendPeriod ?? 'month';
  const spent = account.spend?.since === periodStart(period) ? Number(account.spend.usd) || 0 : 0;
  const capped = typeof account.spendLimit === 'number';
  const pct = capped ? Math.min(100, Math.round(account.spendLimit > 0 ? (spent / account.spendLimit) * 100 : 100)) : 0;
  const line = node('div', 'lim2');
  line.classList.toggle('is-high', pct >= WARN_PCT);
  line.style.setProperty('--v', `${pct}%`);
  line.dataset.tip = capped
    ? t(`account.spend.of.${period}`, { spent: usd.format(spent), limit: usd.format(account.spendLimit) })
    : t(`account.spend.this.${period}`, { spent: usd.format(spent) });
  line.append(node('span', '', t(`account.spend.label.${period}`)), node('small', '', capped ? t('account.spend.cap', { limit: usd.format(account.spendLimit) }) : t('account.spend.no-cap')), node('b', '', usd.format(spent)), node('i'));
  return line;
}

// Settings shows one card per account: its kind mark, name, plan and state, its actions, then its limits. Every card is the same size.
// A Claude or Codex account always shows its 5-hour and weekly limits, 0% when unused; other kinds show the limits they report.
function accountRow(account, claude) {
  const card = node('article', 'acct');
  const primary = account.id === accountState.primary;
  const kind = claude ? 'claude' : account.kind;
  const supported = claude || ACCOUNT_KINDS.has(account.kind);
  const defaultGone = account.kind === 'opencode' && unavailableModels((account.models ?? []).slice(0, 1), opencodeListed).length > 0;
  card.classList.toggle('is-main', primary);
  const invalid = keyKind(account.kind) && account.needsLogin === true;
  card.classList.toggle('is-out', !account.signedIn || invalid);
  const age = account.limits?.at ? t('account.read-ago', { duration: spanText(Date.now() - account.limits.at) }) : '';
  const tile = node('span', `ent__tile k-${kind}`);
  tile.setAttribute('aria-label', kindName(kind));
  tile.append(kindIcon(kind));
  const title = node('span', '', account.name);
  const tip = [account.email, claude ? account.configDir : account.kind === 'opencode' ? '' : account.model, age].filter(Boolean).join('\n');
  if (tip) title.dataset.tip = tip;
  const name = node('span', 'ent__name');
  name.append(title);
  if (primary) name.append(node('span', 'badge', t('account.primary')));
  const sub = account.sameLogin?.length
    ? node('span', 'ent__sub is-warn', t('account.same-sign-in', { names: account.sameLogin.join(', ') }))
    : node('span', 'ent__sub', claude ? account.plan ?? account.email ?? '' : [kindName(kind), account.plan ?? (account.kind === 'opencode' ? '' : account.model)].filter(Boolean).join(' · '));
  if (account.plan && account.planSource === 'google-429') sub.dataset.tip = t('account.plan.google-429');
  const text = node('div', 'ent__text');
  text.append(name, sub);
  const [tone, label, stateTip] = accountStatus(account, supported, defaultGone);
  const dot = node('span', `dot dot--${tone}`, label);
  if (stateTip) dot.dataset.tip = stateTip;
  const corner = node('div', 'acct__corner');
  corner.append(dot);
  if (claude && account.signedIn && !primary) {
    const use = useButton(account, t('account.use-primary'));
    use.classList.add('acct__act');
    corner.append(use);
  }
  corner.append(withMenu(card, account));
  const head = node('header', 'acct__head');
  head.append(tile, text, corner);
  card.append(head);
  // Only a provider that trains on its traffic turns the dot red on a supported account; the note says where to allow it.
  const blocked = supported && tone === 'bad' && !invalid;
  if (blocked) card.append(node('p', 'acct__note', t('account.training-note')));
  const always = account.signedIn && (kind === 'claude' || kind === 'codex');
  const lines = node('div', 'acct__lims');
  lines.append(...accountLimits(account).filter(([, limit]) => always || limit).map(([limitLabel, limit]) => limitLine(limitLabel, limit)));
  if (keyKind(account.kind) && !invalid) lines.append(spendLine(account));
  if (lines.childElementCount) card.append(lines);
  const signable = claude || (ACCOUNT_KINDS.has(account.kind) && delegateSignsIn(account));
  if (invalid) {
    const foot = node('footer', 'acct__foot acct__foot--note');
    const change = node('button', 'btn btn--accent', t('account.key.change'));
    change.type = 'button';
    change.onclick = () => changeKey(account, change);
    foot.append(node('p', 'acct__note', t('account.key.invalid-note')), change);
    card.append(foot);
  } else if (!account.signedIn && supported) {
    const foot = node('footer', 'acct__foot acct__foot--note');
    foot.append(node('p', 'acct__note', signable ? t('account.sign-in-note') : t('account.signed-out')));
    if (signable) {
      const signInButton = node('button', 'btn btn--accent', t('account.steps.sign-in'));
      signInButton.type = 'button';
      signInButton.onclick = () => signInAccount(account, signInButton);
      foot.append(signInButton);
    }
    card.append(foot);
  } else if (!blocked && !lines.childElementCount && !accountsLoading && !accountsError) {
    card.append(node('p', 'acct__note', !supported ? t('account.unsupported') : claude ? t(account.signedIn ? 'account.no-reading.signed-in' : 'account.no-reading.signed-out') : delegateState(account)));
  }
  return card;
}

// Higgsfield is not a delegate: its key lives in a Deck-only file, never in frugal's account list, so its card has no spend line and always reads Unused.
function higgsfieldCard(state) {
  const account = { id: HIGGSFIELD, name: HIGGSFIELD, kind: HIGGSFIELD };
  const card = node('article', 'acct');
  const tile = node('span', `ent__tile k-${HIGGSFIELD}`);
  tile.setAttribute('aria-label', 'Higgsfield');
  tile.append(icon('kind-api'));
  const name = node('span', 'ent__name');
  name.append(node('span', '', account.name), node('span', 'chip chip--neutral', t('account.higgsfield.badge')));
  const sub = node('span', 'ent__sub', 'Higgsfield');
  if (state.tail) sub.append(node('span', 'path', `…${state.tail}`));
  const text = node('div', 'ent__text');
  text.append(name, sub);
  const corner = node('div', 'acct__corner');
  corner.append(node('span', 'dot dot--off', t('account.status.unused')), withMenu(card, account));
  const head = node('header', 'acct__head');
  head.append(tile, text, corner);
  card.append(head, node('p', 'acct__note', t('account.higgsfield.note')));
  return card;
}

// Settings lists accounts by kind in this order; the keys match the kind options in the Add account dialog.
const ACCOUNT_KINDS = new Map([['claude', 'Claude'], ['codex', 'Codex'], ['grok', 'Grok'], ['antigravity', 'Antigravity'], ['opencode', t('account.kind.opencode')], ['openrouter', 'OpenRouter'], ['deepseek', 'DeepSeek'], ['api', t('account.kind.api')]]);
// Kinds of their own that are paid by API key with the provider fixed, and where each one's key comes from. frugal stores them as `api` accounts of that provider; Deck lists them under their own kind.
const KEY_PAGES = { openrouter: 'https://openrouter.ai/settings/keys', deepseek: 'https://platform.deepseek.com/api_keys' };
const HIGGSFIELD = 'higgsfield';
const keyKind = (kind) => kind === 'api' || Object.hasOwn(KEY_PAGES, kind);
// Providers > API keys lists the accounts whose kind is a typed-in key; OpenRouter signs in through the browser and lists with Accounts.
const keyListed = (account) => account.kind === 'api' || account.kind === 'deepseek';
// frugal's order and training lists name every key account `api`; the account list knows its own kind.
const listedKind = (entry) => accountState?.others.find((other) => other.id === entry.id)?.kind ?? entry.kind;
const kindName = (kind) => ACCOUNT_KINDS.get(kind) ?? kind;
const kindIcon = (kind) => icon(ACCOUNT_KINDS.has(kind) ? `kind-${kind}` : 'puzzle');

function drawState(panel, status, failed, loading = false) {
  const message = panel.querySelector('[role="status"]');
  message.textContent = status;
  message.classList.toggle('is-loading', loading);
  panel.hidden = !status;
  panel.querySelector('button').hidden = !failed;
}

// A refresh keeps the readings on screen: the loading line is for a first read only, so the lists do not move down and back.
function drawAccountStatus(panel, empty) {
  const shown = accountState.accounts.length > 0 || accountState.others.length > 0;
  const loading = Boolean(accountsLoading) && !shown;
  drawState(panel, loading ? t('account.loading') : accountsError || empty, Boolean(accountsError), loading);
}

// Every chat meter update asks for the account lists too: a quiet call redraws only when what they show changed, or a minute passed
// (reading ages and reset times), so open menus, focus, hover and scroll in the lists stay put.
let accountsDrawn = '';
function drawAccounts(quiet = false) {
  const { accounts, primary, others } = accountState;
  const main = accounts.find((account) => account.id === primary);
  const currentId = chats.get(activeId)?.account;
  const current = accounts.find((account) => account.id === currentId) ?? main;
  const shown = settingsDialog.open && !$('settings-accounts').closest('[data-section]').hidden;
  const drawn = JSON.stringify([accountState, current?.id, shown, Boolean(accountsLoading), accountsError, opencodeListed, Math.floor(Date.now() / 60_000)]);
  if (quiet && drawn === accountsDrawn) return;
  accountsDrawn = drawn;
  drawAccountStatus($('accounts-state'), current ? '' : t('account.empty-chat'));
  $('accounts').replaceChildren(...(current ? [accountBlock(current, true)] : []));
  $('usage-delegates').hidden = !others.length;
  $('usage-delegate-count').textContent = others.length ? delegateSummary(others) : '';

  if (!settingsDialog.open || $('settings-accounts').closest('[data-section]').hidden) return;
  drawAccountStatus($('settings-accounts-state'), accounts.length ? '' : t('account.empty'));
  const ordered = main ? [main, ...accounts.filter((account) => account !== main)] : accounts;
  const kinds = [...ACCOUNT_KINDS.keys()];
  const rank = (other) => (kinds.includes(other.kind) ? kinds.indexOf(other.kind) : kinds.length);
  const rest = others.filter((other) => other.kind !== 'claude' && !keyListed(other)).sort((a, b) => rank(a) - rank(b));
  const keys = others.filter(keyListed).sort((a, b) => rank(a) - rank(b));
  // A failed listing marks nothing; the model picker's Retry asks again.
  if (!opencodeAsked && others.some((other) => other.kind === 'opencode')) listOpencodeModels().catch((error) => console.warn('opencode:models', error));
  $('settings-accounts-claude').replaceChildren(...ordered.map((account) => accountRow(account, true)));
  $('settings-accounts-other').replaceChildren(...rest.map((account) => accountRow(account, false)));
  $('settings-accounts-other-empty').hidden = rest.length > 0;
  drawAccountStatus($('settings-keys-state'), '');
  drawAccountStatus($('settings-use-state'), '');
  const higgsfield = accountState.higgsfield ? [higgsfieldCard(accountState.higgsfield)] : [];
  $('settings-keys').replaceChildren(...keys.map((account) => accountRow(account, false)), ...higgsfield);
  $('settings-keys-empty').hidden = keys.length + higgsfield.length > 0 || Boolean(accountsLoading || accountsError);
  for (const [sub, total] of [['accounts', ordered.length + rest.length], ['keys', keys.length + higgsfield.length]]) {
    const count = settingsTab('accounts', sub)?.querySelector('.n');
    if (!count) continue;
    count.textContent = total;
    count.hidden = false;
  }
  drawOrder();
  applySettingsFilter();
}

// The delegation order loads with the Accounts section; a move or a mode change saves at once, then reloads it.
const delegationOrder = { list: null, error: '' };

async function loadOrder() {
  if (!delegationOrder.list || delegationOrder.error) {
    delegationOrder.error = '';
    drawOrder();
  }
  try { delegationOrder.list = await deck.accountsOrder(); } catch (error) { delegationOrder.error = String(error); }
  drawOrder();
}

async function setOrder(mode, ids) {
  try { await deck.setAccountsOrder(mode, ids); } catch (error) {
    delegationOrder.error = String(error);
    return drawOrder();
  }
  loadOrder();
}

// The primary account is not a delegate: the list hides it, and saves append it last so the stored order stays complete.
function delegateOrder() {
  const list = delegationOrder.list ?? [];
  const primary = list.filter((entry) => entry.id === accountState.primary);
  return [list.filter((entry) => entry.id !== accountState.primary), primary];
}

function moveOrder(index, step) {
  const [list, primary] = delegateOrder();
  orderMoved = list[index].id;
  [list[index], list[index + step]] = [list[index + step], list[index]];
  delegationOrder.list = [...list, ...primary];
  drawOrder();
  setOrder('custom', delegationOrder.list.map((entry) => entry.id));
}

// Custom order: drag a row or press the arrow keys on its grip. Each list sorts only its own rows; an OpenCode account's models sort inside its row.
let orderDragging = false;
let orderMoved = null;
function sortable(list, save) {
  let dragged = null;
  const clear = () => { for (const item of list.children) item.classList.remove('is-over-top', 'is-over-bot'); };
  const upper = (item, event) => { const box = item.getBoundingClientRect(); return event.clientY < box.top + box.height / 2; };
  for (const item of list.children) {
    item.draggable = true;
    item.ondragstart = (event) => {
      event.stopPropagation();
      dragged = item;
      orderDragging = true;
      item.classList.add('is-drag');
      event.dataTransfer.effectAllowed = 'move';
      event.dataTransfer.setData('text/plain', item.dataset.id);
    };
    item.ondragend = (event) => {
      event.stopPropagation();
      item.classList.remove('is-drag');
      clear();
      dragged = null;
      orderDragging = false;
    };
    item.ondragover = (event) => {
      if (!dragged) return;
      event.stopPropagation();
      if (dragged === item) return;
      event.preventDefault();
      clear();
      item.classList.add(upper(item, event) ? 'is-over-top' : 'is-over-bot');
    };
    item.ondrop = (event) => {
      if (!dragged) return;
      event.stopPropagation();
      event.preventDefault();
      clear();
      orderDragging = false;
      if (dragged === item) return;
      item[upper(item, event) ? 'before' : 'after'](dragged);
      orderMoved = dragged.dataset.id;
      save([...list.children].map((child) => child.dataset.id));
    };
  }
}

function gripButton(id, name, move) {
  const grip = node('button', 'grip');
  grip.type = 'button';
  grip.dataset.move = id;
  grip.setAttribute('aria-label', t('settings.accounts.order.grip', { name }));
  const mark = icon('grip');
  mark.classList.add('icon--sm');
  grip.append(mark);
  grip.onkeydown = (event) => {
    if (event.key !== 'ArrowUp' && event.key !== 'ArrowDown') return;
    event.preventDefault();
    move(event.key === 'ArrowUp' ? -1 : 1);
  };
  return grip;
}

// The models' order is the account's model list; the first one is its default.
async function reorderModels(account, ids) {
  account.models = ids;
  drawOrder();
  try {
    await deck.setAccountModels(account.id, ids);
  } catch (error) {
    showStatus('accounts-status', t('account.models.save-error', { error: error?.message ?? String(error) }), true);
  }
  setAccounts(await deck.getAccounts());
}

function orderModels(entry, delegate, name, custom) {
  const list = node('ol', 'sub');
  list.setAttribute('aria-label', t('settings.accounts.order.models', { name }));
  delegate.models.forEach((model, index) => {
    const item = node('li');
    item.dataset.id = model;
    item.append(node('span', 'ord__name', shortModel(model)), node('span', 'status'), gripButton(`model:${entry.id}:${model}`, shortModel(model), (step) => {
      const ids = delegate.models.slice();
      const to = index + step;
      if (to < 0 || to >= ids.length) return;
      [ids[index], ids[to]] = [ids[to], ids[index]];
      orderMoved = model;
      reorderModels(delegate, ids);
    }));
    list.append(item);
  });
  if (custom) sortable(list, (ids) => reorderModels(delegate, ids));
  return list;
}

const ORDER_OPEN = 'deck.order-open';
function orderOpen() {
  try { return new Set(JSON.parse(localStorage.getItem(ORDER_OPEN) ?? '[]')); } catch { return new Set(); }
}

function orderRow(entry, index, count, custom) {
  const name = accountLabel(entry.id);
  const row = node('li');
  row.dataset.id = entry.id;
  const label = node('span', 'ord__name');
  const mark = kindIcon(listedKind(entry));
  mark.classList.add('icon--sm', `k-${listedKind(entry)}`);
  const delegate = accountState.others.find((other) => other.id === entry.id);
  const models = entry.kind === 'opencode' && delegate?.models?.length ? orderModels(entry, delegate, name, custom) : null;
  if (models) {
    // The account row is the toggle; its models are the indented sub-rows below, remembered per account.
    const open = orderOpen().has(entry.id);
    const toggle = node('button', 'ord__toggle');
    toggle.type = 'button';
    toggle.setAttribute('aria-expanded', String(open));
    toggle.setAttribute('aria-controls', models.id = `ord-models-${entry.id}`);
    const chevron = icon('chevron');
    chevron.classList.add('icon--sm', 'chev');
    toggle.append(chevron, mark, name);
    toggle.onclick = () => {
      const now = toggle.getAttribute('aria-expanded') !== 'true';
      toggle.setAttribute('aria-expanded', String(now));
      models.hidden = !now;
      const ids = orderOpen();
      ids[now ? 'add' : 'delete'](entry.id);
      localStorage.setItem(ORDER_OPEN, JSON.stringify([...ids]));
    };
    models.hidden = !open;
    label.append(toggle);
  } else label.append(mark, name);
  const stats = entry.tries
    ? t('settings.accounts.order.stats', { ok: entry.ok, tries: entry.tries, rate: Math.round((entry.rate ?? 0) * 100) })
    : t('settings.accounts.order.no-tasks');
  row.append(label, node('span', 'status', stats), gripButton(entry.id, name, (step) => {
    if (index + step < 0 || index + step >= count) return;
    orderMoved = entry.id;
    moveOrder(index, step);
  }));
  if (models) row.append(models);
  return row;
}

// A redraw keeps keyboard focus on the same grip. It waits for a drag to end, so the dragged row is not replaced under the pointer.
function drawOrder() {
  if (orderDragging) return;
  const { list, error } = delegationOrder;
  const [shown] = delegateOrder();
  const mode = list?.[0]?.mode === 'custom' ? 'custom' : 'recommended';
  drawState($('settings-order-state'), error || (!list ? t('common.loading') : shown.length ? '' : t('settings.accounts.other-empty')), Boolean(error));
  for (const radio of document.getElementsByName('order-mode')) {
    radio.checked = radio.value === mode;
    radio.disabled = Boolean(error) || !shown.length;
  }
  $('settings-order-hint').textContent = t(`settings.accounts.order.${mode}-hint`);
  $('settings-order-hint').hidden = Boolean(error) || !shown.length;
  const box = $('settings-order');
  box.classList.toggle('is-locked', mode !== 'custom');
  const focused = box.contains(document.activeElement) ? document.activeElement.dataset.move : null;
  box.replaceChildren(...(error || !list ? [] : shown.map((entry, index) => orderRow(entry, index, shown.length, mode === 'custom'))));
  if (mode === 'custom') {
    sortable(box, (ids) => {
      delegationOrder.list = [...ids.map((id) => shown.find((entry) => entry.id === id)), ...delegateOrder()[1]];
      drawOrder();
      setOrder('custom', delegationOrder.list.map((entry) => entry.id));
    });
  }
  if (orderMoved) {
    box.querySelector(`[data-id="${CSS.escape(orderMoved)}"]`)?.classList.add('is-moved');
    orderMoved = null;
  }
  if (focused) box.querySelector(`[data-move="${CSS.escape(focused)}"]`)?.focus();
}

// Model training: frugal skips accounts whose provider may train on their traffic until the user allows them here.
const training = { state: null, error: '', applyError: '', busy: false, someView: false, seq: 0 };
// "Allow only on selected" with nothing checked is stored as off; someView keeps the list on screen.
const trainingMode = () => (training.state?.mode === 'off' && training.someView ? 'some' : training.state?.mode ?? 'off');

// A candidate the current mode does not allow is skipped by frugal, so its row must not say Ready.
function trainingBlocked(account) {
  const { mode, allowed = [], candidates = [] } = training.state ?? {};
  return candidates.some((candidate) => candidate.id === account.id) && (mode === 'off' || (mode === 'some' && !allowed.includes(account.id)));
}

async function loadTraining() {
  const seq = ++training.seq;  // overlapping loads (open, add, apply): only the newest one draws
  training.error = '';
  if (!training.state) drawTraining();
  try {
    const result = await deck.accountCli(['training']);
    if (seq !== training.seq) return;
    if (!result?.training) throw new Error(t('error.update-frugal-for-training'));
    training.state = result.training;
  } catch (error) {
    if (seq !== training.seq) return;
    training.state = null;
    training.error = t('settings.accounts.training.error.load', { error: error?.message ?? String(error) });
  }
  drawTraining();
  drawAccounts();
}

function trainingRow(candidate, allowed) {
  const name = accountState?.others.find((other) => other.id === candidate.id)?.name ?? candidate.id;
  const row = node('div', 'ent ent--plain');
  const text = node('div', 'ent__text');
  const title = node('span', 'ent__name');
  const mark = kindIcon(listedKind(candidate));
  mark.classList.add('icon--sm', `k-${listedKind(candidate)}`);
  title.append(mark, node('span', '', name));
  text.append(title, node('span', 'ent__sub', [candidate.model, candidate.reason].filter(Boolean).join(' · ')));
  const box = node('input', 'switch');
  box.type = 'checkbox';
  box.setAttribute('role', 'switch');
  box.setAttribute('aria-label', name);
  box.value = candidate.id;
  box.checked = allowed.has(candidate.id);
  box.disabled = training.busy;
  box.onchange = () => toggleTraining(box, name);
  const controls = node('div', 'ent__ctl');
  controls.append(box);
  row.append(text, controls);
  return row;
}

function drawTraining() {
  const { state, error, applyError, busy } = training;
  const candidates = state?.candidates ?? [];
  const mode = trainingMode();
  const select = $('settings-training');
  select.value = mode;
  select.disabled = busy || !state || (!candidates.length && mode === 'off');
  $('settings-training-warn').hidden = !state || mode === 'off';
  $('settings-training-state').classList.toggle('row__warn', Boolean(error));
  $('settings-training-state').classList.toggle('row__hint', !error);
  drawState($('settings-training-state'), error || (!state ? t('common.loading') : candidates.length ? '' : t('settings.accounts.training.empty')), Boolean(error));
  const list = $('settings-training-list');
  const allowed = new Set(state?.allowed ?? []);
  list.hidden = mode !== 'some' || !candidates.length;
  list.replaceChildren(...(list.hidden ? [] : candidates.map((candidate) => trainingRow(candidate, allowed))));
  $('settings-training-error').textContent = applyError;
}

async function applyTraining(args) {
  training.busy = true;
  training.applyError = '';
  drawTraining();
  try {
    const result = await deck.accountCli(['training', ...args]);
    if (result.code !== 0) throw new Error(result.last || t('account.error.command-exit', { code: result.code }));
  } catch (error) {
    training.applyError = t('settings.accounts.training.error.save', { error: error?.message ?? String(error) });
  }
  training.busy = false;
  await loadTraining();
}

const askTraining = (title) => askConfirm(title, t('settings.accounts.training.warn'), t('settings.accounts.training.confirm.action'), true);
// `training some` needs at least one id, so an empty selection applies as off.
const someArgs = (ids) => (ids.length ? ['some', ...ids] : ['off']);

$('settings-training').onchange = async () => {
  const select = $('settings-training');
  const mode = select.value;
  const before = trainingMode();
  if (before === 'off' && !await askTraining(t('settings.accounts.training.confirm.title'))) {
    select.value = before;
    return;
  }
  training.someView = mode === 'some';
  const { allowed, candidates } = training.state;
  applyTraining(mode === 'some' ? someArgs(allowed.filter((id) => candidates.some((candidate) => candidate.id === id))) : [mode]);
};

async function toggleTraining(box, name) {
  if (box.checked && !await askTraining(t('settings.accounts.training.confirm.account', { name }))) {
    box.checked = false;
    return;
  }
  training.someView = true;
  applyTraining(someArgs([...$('settings-training-list').querySelectorAll('input:checked')].map((input) => input.value)));
}

$('settings-training-state').querySelector('button').onclick = loadTraining;

for (const radio of document.getElementsByName('order-mode')) radio.onchange = () => setOrder(radio.value, delegateOrder().flat().map((entry) => entry.id));
$('settings-order-state').querySelector('button').onclick = loadOrder;

// Open chats on another account.
const restartable = () => [...chats.values()].filter((chat) => chat.account && chat.state === 'running');
const switchable = (account) => restartable().filter((chat) => chat.account !== account.id);
const isWorking = (chat) => chat.status === 'working' || chat.status === 'waiting';
// A delegate runs inside its chat's frugal server, so a restart ends it with no result: a chat waiting on one is busy too.
async function busyChats(open) {
  const delegating = new Set((await deck.allTasks()).filter((task) => task.running).map((task) => task.chat));
  return open.filter((chat) => isWorking(chat) || delegating.has(chat.id));
}

// Switching accounts moves every open chat with --resume. Busy chats (working, or waiting for an answer) lose their
// turn, so the dialog lists them: switch all, switch only the idle ones (busy ones stay on their account), or cancel.
async function useAccount(account) {
  $('usage').hidePopover();
  const open = switchable(account);
  const busy = await busyChats(open);
  let moving = open;
  if (busy.length) {
    const name = account.email || account.id;
    const choice = await askBusy(busy, busy.length < open.length, {
      title: t('account.switch.title', { name }),
      message: t('account.switch.message', { name }),
      cancel: t('account.switch.cancel-tip'),
      idle: [t('account.switch.idle'), t('account.switch.idle-tip')],
      all: [t('account.switch.all'), t('account.switch.all-tip')],
    });
    if (choice !== 'all' && choice !== 'idle') return;
    if (choice === 'idle') {
      moving = open.filter((chat) => !busy.includes(chat));
      const labels = busy.map((chat) => chat.name).join(', ');
      deck.activityAdd('states', `Busy chats stayed on their account: ${labels}`);
    }
  }
  if (!moving.length) return report(await deck.setPrimary(account.id));
  for (const chat of moving) await switchChat(chat, account, busy.includes(chat));
}

// Busy chats lose their turn on a restart, so they are listed: restart all, only the idle ones, or cancel.
function askBusy(busy, someIdle, text) {
  const dialog = $('switch-dialog');
  $('switch-title').textContent = text.title;
  $('switch-message').textContent = tp('dialog.busy.message', busy.length, { message: text.message });
  $('switch-cancel').dataset.tip = text.cancel;
  [$('switch-idle').textContent, $('switch-idle').dataset.tip] = text.idle;
  [$('switch-all').textContent, $('switch-all').dataset.tip] = text.all;
  $('switch-list').replaceChildren(...busy.map((chat) => {
    const item = node('button', 'row row--interactive');
    item.type = 'button';
    const main = node('span', 'row__main');
    main.append(node('span', 'row__name', chat.name));
    const controls = node('span', 'row__controls');
    controls.append(node('span', 'row__meta', isWorking(chat) ? STATUS_LABEL[chat.status] : t('task.waiting')));
    item.append(main, controls);
    item.onclick = () => activate(chat.id);
    return item;
  }));
  $('switch-idle').hidden = !someIdle;
  switchBusy = new Set(busy.map((chat) => chat.id));
  render();
  dialog.returnValue = '';
  dialog.showModal();
  return new Promise((resolve) => {
    dialog.onclose = () => {
      switchBusy = new Set();
      render();
      resolve(dialog.returnValue);
    };
  });
}

async function switchChatProcess(chat, options) {
  const result = await deck.switchAccount(options);
  if (chats.get(chat.id) === chat && (Object.hasOwn(result, 'claudeVersion') || result.stopped)) {
    chat.claudeVersion = result.claudeVersion;
    drawClaudeRestarts();
  }
  return result;
}

// restart: the user chose to stop this chat's turn, or to restart it on its own account.
async function switchChat(chat, account, restart = false, whenIdle = false) {
  const bypass = whenIdle ? chat.bypassOn : chatBypass(chat, null);
  const admin = whenIdle ? chat.adminOn : await confirmAdmin(bypass, chatAdmin(chat, null));
  const result = await switchChatProcess(chat, { id: chat.id, accountId: account.id, cols: chat.cols, rows: chat.rows, bypass, admin, restart, whenIdle });
  if (chats.get(chat.id) !== chat) {
    if (result.ok && !chats.has(chat.id)) deck.kill(chat.id);
    return result;
  }
  if (result.retry) return result;
  if (!result.error) chat.adminOn = admin;
  chat.error = result.error ?? null;
  if (result.stopped) chat.state = 'error';
  if (result.account) chat.account = result.account;
  render();
  if (!result.error || result.stopped) return result;
  setTimeout(() => {
    if (chat.error !== result.error) return;
    chat.error = null;
    render();
  }, 5000);
  return result;
}

let pluginRefreshPending = false;
async function refreshChatPlugins() {
  try {
    const open = restartable().filter((chat) => chat.pluginRefresh);
    if (!open.length) return;
    const busy = new Set(await busyChats(open));
    for (const chat of open) {
      if (busy.has(chat) || isWorking(chat) || chats.get(chat.id) !== chat || chat.state !== 'running') continue;
      const refresh = chat.pluginRefresh;
      const result = await switchChat(chat, { id: chat.account }, false, true);
      if (!result.retry && chat.pluginRefresh === refresh) chat.pluginRefresh = null;
    }
  } catch (error) {
    deck.debugLog('chat', `Could not refresh chat plugins: ${error}`);
  } finally {
    pluginRefreshPending = [...chats.values()].some((chat) => chat.pluginRefresh && ['running', 'starting'].includes(chat.state));
    if (pluginRefreshPending) setTimeout(refreshChatPlugins, 2000);
    render();
  }
}

// Plugins and a chat's own rules load at launch: the chats they touch restart once idle.
function queueChatRefresh(list, why = 'plugins') {
  const refresh = Symbol();
  for (const chat of list) {
    if (!['running', 'starting'].includes(chat.state)) continue;
    chat.pluginRefresh = refresh;
    chat.refreshWhy = why;
  }
  render();
  if (pluginRefreshPending) return;
  pluginRefreshPending = true;
  void refreshChatPlugins();
}
deck.onPluginsChanged(() => queueChatRefresh(chats.values()));

// frugal: readings refresh with each status line, so an idle chat keeps the last one until its next turn.
function drawMeters() {
  const chat = chats.get(activeId);
  const limits = accountState.accounts.find((account) => account.id === chat?.account)?.limits ?? {};
  const fiveHour = liveLimit(limits.fiveHour);
  const sevenDay = liveLimit(limits.sevenDay);
  const context = chat?.context ?? null;
  const tracksTokens = chat?.inputTokens !== null && chat?.inputTokens !== undefined || chat?.outputTokens !== null && chat?.outputTokens !== undefined;
  const tokenText = tracksTokens ? t('usage.tokens.in-out', { input: compact.format(chat.inputTokens ?? 0), output: compact.format(chat.outputTokens ?? 0) }) : '';
  const sized = chat?.contextTokens !== null && chat?.contextTokens !== undefined && chat?.contextSize !== null && chat?.contextSize !== undefined;
  drawMeter('meter-context', context, context === null ? '' : t('common.percent', { percent: Math.round(context) }));
  $('meter-context').dataset.tip = [sized ? t('usage.context.of', { used: compact.format(chat.contextTokens), total: compact.format(chat.contextSize) }) : '', tokenText].filter(Boolean).join('\n') || t('usage.context.tip');
  const tokens = $('usage-tokens');
  tokens.hidden = !tracksTokens || context !== null;
  if (!tokens.hidden) tokens.querySelector('.measured').textContent = tokenText;
  const button = $('usage-open');
  button.hidden = !chat?.account && !tracksTokens;
  const worst = Math.max(fiveHour?.pct ?? 0, sevenDay?.pct ?? 0);
  const warning = worst >= WARN_PCT;
  button.classList.toggle('is-warn', warning);
  button.dataset.tip = warning ? t('usage.limit-warning.tip') : t('usage.open.tip');
  if (warning) button.textContent = t('usage.limit-percent', { percent: Math.round(worst) });
  else if (context === null) button.textContent = t('usage.label');
  else {
    const bar = node('span', 'ctx__bar');
    const fill = node('i');
    fill.style.width = `${Math.min(100, Math.max(0, context))}%`;
    bar.append(fill);
    button.replaceChildren(t('usage.context.label'), bar, t('common.percent', { percent: Math.round(context) }));
  }
  drawAccounts(true);
}

function markActiveSession() {
  for (const button of $('groups').querySelectorAll('[data-session][aria-current]')) {
    if (button.dataset.session !== activeId) button.removeAttribute('aria-current');
  }
  if (activeId) {
    for (const button of $('groups').querySelectorAll(`[data-session="${CSS.escape(activeId)}"]:not([aria-current])`)) {
      button.setAttribute('aria-current', 'true');
    }
  }
}

function activate(id) {
  deck.debugLog('ui', `activate ${id}`);
  const previous = chats.get(activeId);
  const chat = chats.get(id);
  if (previous !== chat && previous) {
    // A hidden history chat keeps how far it was from the bottom.
    if (previous.shell) previous.fromBottom = fromEnd(previous.shell);
    previous.root.hidden = true;
  }
  if (chat) chat.root.hidden = false;
  activeId = id;
  loadNotices();
  render();
  markActiveSession();
  if (!chat) return syncTerminalButton();
  setAttention(chat, false);
  closeChatNotices(chat.id);
  if (chat.status === 'replied') setStatus(chat, null);
  if (chat.shell) chat.shell.scrollTop = chat.shell.scrollHeight - chat.shell.clientHeight - (chat.fromBottom ?? 0);
  syncTerminalButton();
  syncSize(chat);
  chat.term.focus();
}

function syncSize(chat) {
  if (document.hidden || chat.root.hidden) return;
  chat.fit.fit();
  if (chat.state === 'error' || (chat.term.cols === chat.cols && chat.term.rows === chat.rows)) return;
  chat.cols = chat.term.cols;
  chat.rows = chat.term.rows;
  deck.resize(chat.id, chat.cols, chat.rows);
}

// Ctrl+_ is the undo key of the Claude Code prompt; its TUI has no redo action (2.1.287).
const TUI_UNDO = '\x1f';
// chat:imagePaste of the Claude Code prompt: Alt+V on Windows, Ctrl+V elsewhere (2.1.287).
const TUI_IMAGE_PASTE = navigator.platform === 'Win32' ? '\x1bv' : '\x16';

function handleTerminalKey(chat, event) {
  if (event.type !== 'keydown' || !event.ctrlKey || event.altKey || event.shiftKey || event.metaKey) return true;
  const key = event.key.toLowerCase();
  if (key === 'c' && chat.term.hasSelection()) {
    navigator.clipboard.writeText(chat.term.getSelection());
    chat.term.clearSelection();
  } else if (key === 'v') {
    navigator.clipboard.readText().catch(() => '').then((text) => {
      if (text) chat.term.paste(text);
      else deck.input(chat.id, TUI_IMAGE_PASTE);
      backToTerminal(chat);
    });
  } else if (key === 'z') {
    deck.input(chat.id, TUI_UNDO);
    backToTerminal(chat);
  } else {
    return true;
  }
  event.preventDefault();
  return false;
}

const folderName = (cwd) => cwd.split(/[\\/]/).filter(Boolean).pop() ?? cwd;

let infoPanelOpen = false;
try {
  infoPanelOpen = localStorage.getItem('infoPanel') === 'open';
} catch {}
let infoElapsedClock = 0;
let infoAgentsClock = 0;
let infoRefresh;
// Settings > Chats > Refresh chat details, in ms. 'live' reads every second.
const DETAILS_REFRESH = { live: 1000, 2: 2000, 5: 5000, 10: 10000, 30: 30000 };
const detailsRefresh = () => {
  const saved = localStorage.getItem('detailsRefresh');
  return Object.hasOwn(DETAILS_REFRESH, saved) ? saved : '5';
};
function startInfoElapsed() {
  clearInterval(infoElapsedClock);
  if (document.hidden || !infoChatId || !$('info-chat').open) return;
  const chat = chats.get(infoChatId);
  const tick = () => {
    const detail = $('info-elapsed');
    const text = elapsed(chat);
    if (detail && detail.textContent !== text) detail.textContent = text;
  };
  tick();
  infoElapsedClock = setInterval(tick, 1000);
}

function startInfoClock() {
  clearInterval(infoAgentsClock);
  if (document.hidden || !infoChatId) return;
  infoRefresh();
  infoAgentsClock = setInterval(infoRefresh, DETAILS_REFRESH[detailsRefresh()]);
}
let infoChatId = null;
let infoGeneration = 0;

function elapsed(chat) {
  if (!chat.startedAt) return '';
  const seconds = Math.max(0, Math.floor((Date.now() - chat.startedAt) / 1000));
  const minutes = Math.floor(seconds / 60);
  return minutes < 60 ? `${minutes}:${String(seconds % 60).padStart(2, '0')}` : `${Math.floor(minutes / 60)}:${String(minutes % 60).padStart(2, '0')}:${String(seconds % 60).padStart(2, '0')}`;
}

function drawInfo(chat) {
  if (document.hidden || !infoPanelOpen || !chat || chat.id !== activeId || !$('info-chat').open) return;
  const account = [...accountState.accounts, ...accountState.others].find((entry) => entry.id === chat.account);
  const context = [chat.context != null ? t('common.percent', { percent: Math.round(chat.context) }) : '', chat.contextTokens != null && chat.contextSize != null ? t('usage.context.ratio', { used: compact.format(chat.contextTokens), total: compact.format(chat.contextSize) }) : ''].filter(Boolean).join(' \u00b7 ');
  const tokens = chat.inputTokens != null || chat.outputTokens != null ? t('info.tokens.in-out', { input: compact.format(chat.inputTokens ?? 0), output: compact.format(chat.outputTokens ?? 0) }) : '';
  const canSwitch = (chat.state === 'running' || chat.state === 'starting') && chat.account;
  const permissions = [chat.adminOn && t('badge.admin.label'), chat.bypassOn && t('info.permissions.bypass')].filter(Boolean).join(' \u00b7 ') || t('info.permissions.default');
  const permissionActions = [
    canSwitch && !chat.bypassOn && !bypassOn() && infoAction('shield', t('badge.bypass.tip'), () => toggleBypass(chat)),
    canSwitch && !chat.adminOn && !adminOn() && infoAction('lock', t('badge.admin.tip'), () => toggleAdmin(chat)),
  ].filter(Boolean);
  const rows = [
    ['topic', t('info.task'), chat.name, 'info-title', [], infoTitleTip(chat)],
    ['activity', t('info.state'), STATE_LABEL[chat.state](chat)],
    ['terminal', t('info.session'), chat.id.split('-')[0], 'info-session'],
    ['user', t('clean.col.account'), account?.name ?? chat.account],
    ['sparkle', t('account.model.label'), chat.model],
    ['gauge', t('sort.effort.label'), chat.effort],
    ['shield', t('settings.permissions.title'), permissions, null, permissionActions],
    ['clock', t('info.elapsed'), elapsed(chat), 'info-elapsed'],
    ['context', t('usage.context.label'), context],
    ['hash', t('info.tokens'), tokens],
    ['coin', t('info.cost'), chat.cost > 0 ? t('common.cost-usd', { amount: chat.cost.toFixed(2) }) : ''],  // Claude Code may report 0 for a chat it did not price
  ];
  const session = currentIndex?.sessions?.find((s) => s.id === chat.id);
  const parent = session?.parentId && currentIndex.sessions.find((s) => s.id === session.parentId);
  const earlier = session && chatsById.get(session.chatId);
  const sessionCount = earlier ? earlier.earlier.length + 1 : 0;
  const links = [
    session && infoLink('link', t('chat.link.linked'), parent ? (chatsById.get(parent.chatId) ?? parent).title : t('info.link.none'), parent ? `${(chatsById.get(parent.chatId) ?? parent).title}
${t('chat.link.linked-tip')}` : t('chat.link.tip'), linkChat),
    sessionCount >= 2 && infoLink('topic', t('info.sessions'), String(sessionCount), t('info.sessions.tip'), showChatHistory),
  ].filter(Boolean);
  // The kept rows' buttons act on the chat they were built for.
  const details = $('info-details');
  if (details.owner !== chat) details.replaceChildren();
  details.owner = chat;
  patchChildren(details, [...rows.filter(([, , value]) => value != null && value !== '').flatMap((row) => infoRow(...row)), ...links.flat()]);
  const sessionId = $('info-session');
  if (sessionId) sessionId.dataset.tip = chat.id;
}
// A key-value pair of the details panel: icon and label at the start, value at the end.
function infoRow(name, label, value, id, actions = [], tip) {
  const term = node('dt', '', label);
  const mark = icon(name);
  mark.classList.add('icon--sm');
  term.prepend(mark);
  const detail = node('dd');
  const text = node('span', 'kv__v', value);
  if (id) text.id = id;
  if (tip) text.dataset.tip = tip;
  detail.append(text, ...actions);
  return [term, detail];
}
// A details value that is itself the control.
function infoLink(name, label, value, tip, run) {
  const [term, detail] = infoRow(name, label, '');
  const button = node('button', 'kv__v kv__link', value);
  button.type = 'button';
  button.dataset.tip = tip;
  button.onclick = () => run(button);
  detail.replaceChildren(button);
  return [term, detail];
}
// A small icon action at the end of a details value.
function infoAction(name, tip, run) {
  const button = node('button', 'btn btn--icon btn--ghost');
  button.type = 'button';
  const mark = icon(name);
  mark.classList.add('icon--sm');
  button.append(mark);
  button.dataset.tip = tip;
  button.setAttribute('aria-label', tip);
  button.onclick = run;
  return button;
}

const TASK_STATUS = { running: t('chat.state.running'), retrying: t('info.status.retrying'), done: t('info.done.label'), failed: t('info.failed.label'), changed: t('info.status.changed'), timeout: t('info.status.timeout'), cancelled: t('info.cancelled.label'), interrupted: t('info.status.interrupted'), background: t('info.status.background'), stopped: t('info.status.stopped'), killed: t('info.status.killed'), 'not delegated': t('task.not-delegated') };

// Accounts go by the name the usage panel shows; a run job with no account ran its command here, with no model.
const accountLabel = (id) => [...accountState.accounts, ...accountState.others].find((account) => account.id === id)?.name ?? id.replace(/^oc-/, '');
// Local: subagents of the chat and run jobs that ran here. A delegate job's account is logged only when it ends, so its kind marks it while it runs.
const isLocal = (task) => !task.account && (!task.kind || task.kind === 'run');
const taskAccount = (task) => (task.account ? accountLabel(task.account) : task.kind === 'run' ? t('info.local.label') : '');
const taskSpan = (seconds) => (seconds == null ? '' : seconds < 60 ? tp('time.seconds', seconds) : spanText(seconds * 1000));
// A run job's command names it, without the cd, export and set steps around it.
const commandTitle = (check) => check.split(/;|&&/).map((part) => part.trim()).filter((part) => part && !/^(set|export|cd|taskkill)\b|^\w+=/.test(part)).join(' && ') || check;
// The one title a task, delegate, command or monitor shows: list row, card heading, its tip, notices and the token estimate.
// From what the item was asked to do, never its result, so every place summarizes the same text.
const activityTitle = (entry) => ('shell' in entry ? entry.description || commandTitle(entry.command) : entry.check ? commandTitle(entry.check) : entry.description || entry.name);
// The text its description says what it is about.
const activityAbout = (entry) => ('shell' in entry ? entry.command || entry.description : entry.check || entry.description || entry.name);

const isFailed = (task) => task.status === 'failed' || task.status === 'not delegated';
// An edit whose check failed with no error, or the same way twice: the check or the brief was wrong, the changes stay in the tree.
const checkFailed = (task) => task.status === 'failed' && task.kind === 'edit' && task.cause === 'brief';
const taskStatus = (task) => (checkFailed(task) ? t('task.check-failed') : TASK_STATUS[task.status] ?? task.status);
const TASK_CAUSES = ['account', 'env', 'brief', 'code', 'frugal'];
const timedOut = (text) => /timed out/i.test(text ?? '');
// Earlier failed tries make a running task retrying and a finished one done after retries; a failure that left changes in the tree is its own state.
function taskState(task) {
  const retries = task.failures?.length;
  if (task.running) return retries ? 'retrying' : 'running';
  if (task.status === 'cancelled') return 'cancelled';
  if (!isFailed(task)) return retries ? 'retried' : 'done';
  if (checkFailed(task) || /after changing/.test(task.result ?? '')) return 'changed';
  return timedOut(task.result) || timedOut(task.failures?.at(-1)?.reason) ? 'timeout' : 'failed';
}
const stateLabel = (state, task) => (state === 'retried' ? tp('info.status.retried', task.failures.length) : TASK_STATUS[state]);
const STATUS_MARK = { running: 'working', live: 'live', done: 'check', retried: 'check-retry', changed: 'alert', timeout: 'clock', failed: 'x', cancelled: 'cancel', interrupted: 'cancel', stopped: 'cancel', killed: 'cancel', retrying: 'retry', background: 'moon' };
const TASK_RANK = { running: 0, retrying: 0, failed: 1, changed: 1, timeout: 1, cancelled: 2, done: 2, retried: 2 };
function statusMark(state, label) {
  const mark = node('span', `st is-${state}`);
  // Inlined, so CSS can move the parts: loops while work goes on, once for failed, timeout and changed, still when done.
  const image = state === 'running' ? workingIcon() : inlineIcon(STATUS_MARK[state]);
  image.setAttribute('aria-hidden', 'true');
  mark.append(image);
  mark.setAttribute('role', 'img');
  mark.setAttribute('aria-label', label);
  return mark;
}
const typeChip = (type, label) => node('span', `chip chip--${type}`, label);
const listItem = (child) => {
  const item = node('li');
  item.append(child);
  return item;
};

// Every activity row has a detail card: a hover or keyboard focus shows it beside the row, a click pins it there
// until a click outside or Escape. A row carries its card's key in data-card and builds the content in row.card().
const card = node('div', 'card');
card.popover = 'manual';
document.body.append(card);
observeStatus(card);
const CARD_DELAY = 250;
let cardRow = null;
let cardPinned = false;
let cardTimer = 0;
const rowControl = (row) => (row.matches('button') ? row : row.querySelector('button'));

// A one-line title is measured where it is drawn; only one that overflows asks for a summary, sized to the characters that fit.
// A description is asked for every item, sized to the line it has, whether or not its source fits.
const fitted = new Map(); // slot, item and text -> the characters last asked for
const titled = new WeakMap();
const wrapped = new Set(); // detail blocks measured wrapping past NEEDED_LINES, asked for as needed:wrapped
let fitTimer = 0;
let resizeTimer = 0;
const fitKey = ({ slot, item, original }) => `${slot}\n${item}\n${original}`;
// A description shows only once summarized: until then its source is on screen already, as the title or the command.
// Kept in place with no height, so its overflow is still measured and asks for one.
// Every item the open chats' details hold is queued at once, so the progress shows the real total and drawing then reads the cache.
// Drawing alone asked one at a time: only a row or card on screen was measured, and the queue's count restarted with each.
// A line item not drawn yet takes the room last measured for its kind of row; a description before any card was open, a row's.
const rooms = new Map(); // slot -> the characters one line of it held when last measured
const slotOf = (item) => (item === 'tabs' ? 'tab' : item === 'descriptions' ? 'about' : 'row');
let prefetchTimer = 0;
function prefetchSummaries() {
  clearTimeout(prefetchTimer);
  prefetchTimer = setTimeout(async () => {
    if (!summaries.enabled() || !summaries.ai()) return;
    const pairs = await openChatTexts().catch(() => []);
    summaries.prefetch(pairs.map(([item, original]) => {
      if (!summaries.oneLine(item)) return [item, original];
      const slot = slotOf(item);
      const key = fitKey({ slot, item, original });
      const chars = fitted.get(key) ?? lineChars(item, original, rooms.get(slot) ?? rooms.get('row'));
      if (chars === null) return null;
      fitted.set(key, chars);
      return [item, original, chars];
    }).filter(Boolean));
  }, 300);
}
const quietAbout = (element, item, original) => element.classList.toggle('is-quiet', item === 'descriptions' && element.textContent === original);

function summaryTitle(element, item, original, slot = 'row') {
  const info = { item, original, slot };
  titled.set(element, info);
  element.dataset.fit = '';
  const text = summaries.view(item, original, fitted.get(fitKey(info)));
  if (element.textContent !== text) element.textContent = text;
  quietAbout(element, item, original);
  // One line holds also while the summary is pending or after it failed.
  element.classList.toggle('is-line', summaries.oneLine(item));
  fitTimer ||= setTimeout(fitTitles, 60);
}

function fitTitles() {
  fitTimer = 0;
  if (!summaries.enabled()) return;
  for (const element of card.querySelectorAll('[data-wrap]')) {
    const key = element.dataset.wrap;
    if (wrapped.has(key)) continue;
    const style = getComputedStyle(element);
    const lines = visualLines(element.getBoundingClientRect().height, parseFloat(style.lineHeight) || parseFloat(style.fontSize) * 1.4);
    if (lines <= NEEDED_LINES) continue;
    wrapped.add(key);
    if (cardRow?.isConnected) {
      drawCard();
      placeCard();
    }
  }
  for (const element of document.querySelectorAll('[data-fit]')) {
    const info = titled.get(element);
    if (!info || !summaries.oneLine(info.item)) continue;
    const full = element.textContent === info.original;
    const room = lineRoom(element.clientWidth, element.scrollWidth, element.textContent.length);
    if (room !== null) {
      // The first measure of a kind of row lets the rest of the open chats be asked with it.
      if (!rooms.has(info.slot)) prefetchSummaries();
      rooms.set(info.slot, room);
    }
    let chars = lineCapacity(element.clientWidth, element.scrollWidth, element.textContent.length);
    if (chars === null && info.item === 'descriptions' && full) chars = room;
    if (chars === null) continue;
    const key = fitKey(info);
    const last = fitted.get(key);
    if (last !== undefined) {
      // The original waits for its summary, so only a narrower box asks again; a summary that still overflows asks for fewer.
      if (full ? chars >= last : last <= LINE_MIN) continue;
      if (!full) chars = Math.min(chars, last - 1);
    }
    fitted.set(key, chars);
    element.textContent = summaries.view(info.item, info.original, chars);
    quietAbout(element, info.item, info.original);
  }
}

// A drag of the details panel fires this for every pixel: wait for it to settle before asking.
const refit = new ResizeObserver(() => {
  clearTimeout(resizeTimer);
  resizeTimer = setTimeout(() => (fitTimer ||= setTimeout(fitTitles, 0)), 250);
});
refit.observe($('info-panel'));
refit.observe($('tabs'));
refit.observe(card);

function originalButton(open, toggle) {
  const button = node('button', 'fail__orig', t(open ? 'summary.show-summary' : 'summary.show-original'));
  button.type = 'button';
  button.dataset.tip = t(open ? 'summary.show-summary.tip' : 'summary.show-original.tip');
  button.onclick = (event) => {
    event.stopPropagation(); // The redraw detaches the button, which would read as a click outside the card.
    toggle();
  };
  return button;
}

// The link inside the open card; its key names the box it opens.
function originalLink(key) {
  const button = originalButton(shownInFull.has(key), () => {
    if (!shownInFull.delete(key)) shownInFull.add(key);
    if (!cardRow) return;
    drawCard();
    placeCard();
    card.querySelector(`[data-act="${CSS.escape(key)}"]`)?.focus();
  });
  button.dataset.act = key;
  // Part of the markup, so a redraw never keeps a link bound to another box.
  button.dataset.open = shownInFull.has(key);
  return button;
}

function summaryBlock({ outItem, outKey, outLabel, out }) {
  const short = summaries.view(outItem, out);
  const block = cardBlock(outLabel, shownInFull.has(outKey) ? out : short);
  if (short !== out) block.append(originalLink(outKey));
  return block;
}

function bindSummary(element, item, original) {
  const bound = boundSummaries.get(element);
  const open = bound?.original === original && bound.open;
  boundSummaries.set(element, { item, original, open });
  drawBound(element);
}

function drawBound(element) {
  const bound = boundSummaries.get(element);
  // Something else wrote here since: the element is no longer ours.
  if (bound.drawn !== undefined && element.textContent !== bound.drawn) return void boundSummaries.delete(element);
  const short = summaries.view(bound.item, bound.original);
  element.textContent = bound.open ? bound.original : short;
  if (short !== bound.original) {
    element.append(' ', originalButton(bound.open, () => {
      bound.open = !bound.open;
      drawBound(element);
      element.querySelector('button')?.focus();
    }));
  }
  bound.drawn = element.textContent;
}

// Summaries finish one by one; one redraw covers those that land together.
function drawSummaries() {
  clearTimeout(summaryRedraw);
  summaryRedraw = setTimeout(() => {
    for (const chat of chats.values()) {
      const label = chat.tab?.querySelector('.tab__label');
      if (label) summaryTitle(label, 'tabs', chat.name, 'tab');
    }
    // The Tasks list in Settings is drawn once, so its titles change in place.
    for (const row of $('tasks-list').querySelectorAll('[data-card]')) summaryTitle(row.querySelector('.act__t'), ...row.summary);
    drawSubagents(infoTasks, infoCommands);
    drawCommands(infoCommands);
    refreshFailureNotices();
    for (const element of [...boundSummaries.keys()]) drawBound(element);
    if (cardRow?.isConnected) {
      drawCard();
      placeCard();
    }
  }, 50);
}

// The [item, text] pairs the open chats show now, for the token estimate.
async function openChatTexts() {
  const pairs = [];
  await Promise.all([...chats.values()].map(async (chat) => {
    pairs.push(['tabs', chat.name]);
    const [tasks, commands] = await Promise.all([deck.subagents(chat.id, chat.cwd), deck.commands(chat.id, chat.cwd)]).catch(() => [[], []]);
    for (const task of tasks.slice(-20)) {
      const delegate = !/:agent-[^:]+\.jsonl$/.test(task.key) && task.kind !== 'run';
      pairs.push([taskItem(task, delegate), activityTitle(task)]);
      pairs.push(['descriptions', activityAbout(task)]);
      for (const f of task.failures ?? []) pairs.push([f.cause === 'account' ? 'errors' : 'failures', f.reason]);
      if (!task.failures?.length && task.result && ['failed', 'not delegated', 'cancelled', 'interrupted'].includes(task.status)) {
        pairs.push([task.cause === 'account' ? 'errors' : 'failures', task.result]);
      }
      pairs.push([task.cause === 'account' && isFailed(task) ? 'errors' : 'results', task.result]);
    }
    for (const command of commands.slice(-20)) {
      pairs.push([commandItem(command), activityTitle(command)]);
      pairs.push(['descriptions', activityAbout(command)]);
    }
  }));
  return pairs;
}

function syncSummarySettings() {
  const on = summaries.enabled();
  const ai = summaries.ai();
  $('settings-summaries').checked = on;
  for (const [item] of SUMMARY_ITEMS) {
    for (const radio of document.getElementsByName(`summary-${item}`)) {
      radio.checked = radio.value === summaries.mode(item);
      // A description is new text, which only AI can write.
      radio.disabled = !on || (item === 'descriptions' && !ai);
    }
  }
}

function setSummaries(on) {
  localStorage.setItem('summaries', on);
  syncSummarySettings();
  summaries.reset();
  if (on) prefetchSummaries();
}

$('settings-summaries').onchange = (event) => setSummaries(event.target.checked);
const AI_MODELS = { haiku: 'Haiku', sonnet: 'Sonnet', opus: 'Opus' };
const AI_CHOICES = {
  summaries: ['local', ...Object.keys(AI_MODELS)], titles: Object.keys(AI_MODELS), ask: Object.keys(AI_MODELS), mcp: ['local', ...Object.keys(AI_MODELS)],
};
function aiOption(value) {
  const option = new Option('', value);
  const label = node('span', 'opt', value === 'local' ? t('settings.ai.local') : AI_MODELS[value]);
  label.append(node('small', '', t(`settings.ai.${value}.hint`)));
  option.append(label, node('span', 'opt__meta', t(value === 'local' ? 'settings.ai.meta.local' : 'settings.ai.meta.account')));
  return option;
}
function drawAiModels() {
  drawAiLocal();
  $('settings-ai-fallback').checked = aiFallback;
}
for (const [feature, values] of Object.entries(AI_CHOICES)) {
  const select = $(`settings-ai-${feature}`);
  select.append(...values.map(aiOption));
  select.onchange = async () => {
    const before = aiChoices[feature];
    const value = select.value;
    // Summarizing the open chats spends tokens, so the first AI choice for summaries asks, as the old switch did.
    if (feature === 'summaries' && before === 'local' && !value.includes('@') && chats.size) {
      select.disabled = true;
      // A failed count still asks, with what the tabs alone would cost.
      const count = await openChatTexts().then((pairs) => summaries.pending(pairs)).catch(() => chats.size);
      select.disabled = false;
      const tokens = (count * TOKENS_PER_TEXT).toLocaleString(currentLanguage());
      if (count && !await askConfirm(t('summary.confirm.title'), tp('summary.confirm.text', chats.size, { tokens }), t('summary.confirm.action'))) {
        select.value = before;
        return;
      }
    }
    try {
      await deck.aiModelSet(feature, value);
    } catch (error) {
      select.value = before;
      return showStatus('settings-ai-status', t('settings.ai.error', { error }), true);
    }
    aiChoices[feature] = value;
    if (feature !== 'summaries') return;
    syncSummarySettings();
    summaries.reset();
    if (value !== 'local') prefetchSummaries();
  };
}
$('settings-ai-fallback').onchange = (event) => {
  const on = event.target.checked;
  deck.aiFallbackSet(on).then(() => { aiFallback = on; }, (error) => {
    event.target.checked = aiFallback;
    showStatus('settings-ai-status', t('settings.ai.error', { error }), true);
  });
};
// Settings > Providers > Local models: Ollama, LM Studio and llama.cpp on this PC and on machines the person added (local_models.rs). The
// models they list are offered in the Deck AI features' selects above, as "<server> <host>" and the model's name.
const SERVER_NAMES = { ollama: 'Ollama', lmstudio: 'LM Studio', llamacpp: 'llama.cpp' };
const LOCAL_PORTS = { ollama: 11434, lmstudio: 1234, llamacpp: 8080 };
const localState = { loaded: false, loading: false, error: '', pc: [], machines: [], exposed: null };
let localRun = 0;
let localFound = null;
const localGroup = (id) => $(id).closest('.group__rows');
const localServers = () => [...localState.pc, ...localState.machines];
const localCount = (server) => tp('settings.local.count', server.models.length);
const localError = (code) => t(`settings.local.err.${['invalid', 'timeout', 'refused', 'dns', 'none', 'exists'].includes(code) ? code : code === 'http' ? 'none' : 'failed'}`);
// The address as the person reads it: no port when it is the server's own.
const localHost = (server) => {
  const [host, port] = server.addr.startsWith('[') ? [server.addr.slice(0, server.addr.indexOf(']') + 1), server.addr.slice(server.addr.indexOf(']') + 2)] : server.addr.split(':');
  return Number(port) === LOCAL_PORTS[server.kind] ? host : server.addr;
};
const localDetail = (model) => {
  const gigabytes = model.size ? `${new Intl.NumberFormat(currentLanguage(), { maximumFractionDigits: 1 }).format(model.size / 1e9)} GB` : '';
  return [gigabytes, model.quant, model.params].filter(Boolean).join(' · ');
};

function localDot(className, text) { return node('span', `dot ${className}`, text); }
function localHint(text) { return node('p', 'row__hint', text); }
function localWarn(text, bad = false) {
  const warn = node('p', bad ? 'row__warn row__warn--bad' : 'row__warn');
  const mark = icon('warn');
  mark.classList.add('icon--sm');
  warn.append(mark, node('span', '', text));
  return warn;
}
function localSwitch(checked, disabled, onchange) {
  const input = node('input', 'switch');
  input.type = 'checkbox';
  input.setAttribute('role', 'switch');
  input.checked = checked;
  input.disabled = disabled;
  input.onchange = () => onchange(input);
  return input;
}
function localToggle(name, checked, disabled, id) {
  const input = localSwitch(checked, disabled, (box) => localUse(id, box));
  input.setAttribute('aria-label', t('settings.local.use-named', { name }));
  const label = node('label', 'sw');
  label.append(node('span', '', t('settings.local.use')), input);
  return label;
}
function localRow(name, status, sub, controls, ...rest) {
  const row = node('div', 'ent ent--plain');
  const text = node('div', 'ent__text');
  const title = node('span', 'ent__name');
  title.append(node('span', '', name), ...status);
  const line = node('span', 'ent__sub');
  line.append(...sub);
  text.append(title, line);
  const ctl = node('div', 'ent__ctl');
  ctl.append(...controls);
  row.append(text, ctl, ...rest);
  return row;
}

async function localUse(id, input) {
  const on = input.checked;
  input.disabled = true;
  try {
    await deck.localUseSet(id, on);
  } catch (error) {
    input.checked = !on;
    input.disabled = false;
    return showStatus('pv-status', t('settings.ai.error', { error }), true);
  }
  for (const server of localServers()) {
    if (server.id === id) server.off = !on;
    for (const model of server.models) if (model.ref === id) model.off = !on;
  }
  drawLocal();
  refreshAiChoices();
}

function pcRow(server) {
  const name = SERVER_NAMES[server.kind];
  const exposed = server.kind === 'ollama' && server.running && localState.exposed;
  const address = exposed ? (/:\d+$/.test(exposed.replace(/^[a-z]+:\/\//i, '')) ? exposed.replace(/^[a-z]+:\/\//i, '') : `${exposed.replace(/^[a-z]+:\/\//i, '')}:${LOCAL_PORTS.ollama}`) : server.addr;
  const sub = [node('span', 'path', address)];
  if (server.running && server.version) sub.push(node('span', 'ver', `v${server.version}`));
  if (server.running) sub.push(node('span', '', localCount(server)));
  const status = [server.running ? (exposed || server.cve ? localDot('dot--warn', t('settings.local.warned')) : localDot('dot--ok', t('settings.local.running'))) : localDot('dot--off', t('settings.local.stopped'))];
  const hint = server.running ? t(`settings.local.${server.kind}.hint`) : t(`settings.local.${server.kind}.off`);
  const rest = [localHint(hint)];
  if (exposed) rest.push(localWarn(t('settings.local.warn-net', { host: exposed })));
  if (server.cve) rest.push(localWarn(t('settings.local.warn-cve', { version: server.version })));
  return localRow(name, status, sub, [localToggle(name, !server.off, !server.running, server.id)], ...rest);
}

function machineRow(server) {
  const name = SERVER_NAMES[server.kind];
  const sub = [node('span', 'path', server.addr)];
  if (server.running && server.version) sub.push(node('span', 'ver', `v${server.version}`));
  if (server.running) sub.push(node('span', '', localCount(server)));
  const controls = [];
  if (!server.running) {
    const retry = node('button', 'btn btn--xs', t('common.retry'));
    retry.type = 'button';
    retry.onclick = () => retryMachine(server, retry);
    controls.push(retry);
  }
  const remove = node('button', 'btn btn--xs btn--ghost', t('settings.local.remove'));
  remove.type = 'button';
  remove.onclick = () => removeMachine(server);
  controls.push(remove, localToggle(server.addr, !server.off, !server.running, server.id));
  const date = server.added ? new Intl.DateTimeFormat(currentLanguage(), { dateStyle: 'medium' }).format(server.added * 1000) : '';
  const rest = server.running ? [localHint(t('settings.local.responded', { ms: server.ms, date }))] : [localWarn(localError(server.error), true)];
  if (server.running && server.cve) rest.push(localWarn(t('settings.local.warn-cve', { version: server.version })));
  return localRow(name, [server.running ? localDot(server.cve ? 'dot--warn' : 'dot--ok', t(server.cve ? 'settings.local.warned' : 'settings.local.verified')) : localDot('dot--bad', t('settings.local.offline'))], sub, controls, ...rest);
}

function modelRow(server, model) {
  const sub = [node('span', '', `${SERVER_NAMES[server.kind]} ${localHost(server)}`)];
  const detail = localDetail(model);
  if (detail) sub.push(node('span', 'path', detail));
  const input = localSwitch(!model.off, server.off, (box) => localUse(model.ref, box));
  input.setAttribute('aria-label', t('settings.local.use-named', { name: model.name }));
  input.dataset.tip = t('settings.local.use');
  return localRow(model.name, [], sub, [input]);
}

// One state per group: normal, loading, empty or error, shown as the preview does with data-st.
function localSt(rows, state) {
  for (const part of rows.querySelectorAll(':scope > [data-st]')) part.hidden = !part.dataset.st.split(' ').includes(state);
}

function drawLocal() {
  const failed = Boolean(localState.error);
  const loading = localState.loading && !localState.loaded;
  const running = localServers().filter((server) => server.running);
  const models = running.flatMap((server) => server.models.map((model) => [server, model]));
  const pcState = loading ? 'loading' : failed ? 'error' : localState.pc.some((server) => server.running) ? 'normal' : 'empty';
  $('pv-pc').replaceChildren(...localState.pc.map(pcRow));
  localSt(localGroup('pv-pc'), pcState);
  $('pv-pc-error').textContent = t('settings.local.error', { error: localState.error });
  $('pv-nrows').replaceChildren(...localState.machines.map(machineRow));
  localSt(localGroup('pv-nrows'), loading ? 'loading' : failed || !localState.machines.length ? 'empty' : 'normal');
  $('pv-models').replaceChildren(...models.map(([server, model]) => modelRow(server, model)));
  localSt(localGroup('pv-models'), loading ? 'loading' : models.length ? 'normal' : 'empty');
  $('pv-rescan').disabled = localState.loading;
  for (const button of document.querySelectorAll('[data-pv-rescan]')) button.disabled = localState.loading;
  const count = settingsTab('accounts', 'local')?.querySelector('.n');
  if (count) {
    count.textContent = models.length;
    count.hidden = !localState.loaded;
  }
  drawAiLocal();
  drawDownload();
  applySettingsFilter();
}

async function loadLocalModels() {
  if (!settingsDialog.open) return;
  const run = ++localRun;
  localState.loading = true;
  $('pv-scanning').textContent = t('settings.local.scanning', { ollama: LOCAL_PORTS.ollama, lmstudio: LOCAL_PORTS.lmstudio, llamacpp: LOCAL_PORTS.llamacpp });
  if (!recState.loaded) loadRecommended();
  drawLocal();
  let reply = null;
  let error = '';
  try {
    reply = await deck.localScan();
    if (reply?.error) error = reply.detail || localError(reply.error);
  } catch (failure) {
    error = String(failure);
  }
  if (run !== localRun) return;
  localState.loading = false;
  localState.error = error;
  if (!error) Object.assign(localState, { pc: reply.pc, machines: reply.machines, exposed: reply.exposed, loaded: true });
  drawLocal();
  refreshAiChoices();
}

async function retryMachine(server, button) {
  button.disabled = true;
  button.setAttribute('aria-busy', 'true');
  try {
    const reply = await deck.localModels(server.kind, server.addr);
    if (reply.server) localState.machines = localState.machines.map((machine) => (machine.id === server.id ? { ...reply.server, added: machine.added } : machine));
  } catch (error) {
    deck.debugLog('ui', `local models retry failed: ${error}`);
  }
  drawLocal();
  refreshAiChoices();
}

async function removeMachine(server) {
  try {
    await deck.localMachineRemove(server.kind, server.addr);
  } catch (error) {
    return showStatus('pv-status', t('settings.ai.error', { error }), true);
  }
  localState.machines = localState.machines.filter((machine) => machine.id !== server.id);
  drawLocal();
  refreshAiChoices();
  showUndo(t('settings.local.removed', { addr: server.addr }), async () => {
    try {
      await deck.localMachineRestore(server.kind, server.addr, server.added ?? 0);
    } catch (error) {
      showStatus('pv-status', t('settings.ai.error', { error }), true);
    }
    loadLocalModels();
  });
}

// The add form: verify finds out what answers and lists its models; Add saves it.
const localForm = { addr: $('pv-naddr'), type: $('pv-ntype'), verify: $('pv-nverify'), add: $('pv-nadd'), res: $('pv-nres'), hint: $('pv-nhint'), panel: $('pv-npanel'), open: $('pv-nopen') };
function localFormReset() {
  localForm.res.replaceChildren();
  localForm.add.disabled = true;
  localFound = null;
  localForm.hint.hidden = false;
}
function localFormClose() {
  localForm.panel.hidden = true;
  localForm.open.setAttribute('aria-expanded', 'false');
  localForm.open.focus();
}
function localFormError(code, detail) {
  localForm.res.replaceChildren(localWarn(code === 'failed' && detail ? detail : localError(code), true));
}
localForm.open.onclick = () => {
  const opening = localForm.panel.hidden;
  localForm.panel.hidden = !opening;
  localForm.open.setAttribute('aria-expanded', opening);
  if (opening) {
    localFormReset();
    localForm.addr.focus();
  } else {
    localForm.open.focus();
  }
};
$('pv-ncancel').onclick = localFormClose;
localForm.addr.oninput = () => {
  localForm.verify.disabled = !localForm.addr.value.trim();
  localFormReset();
};
localForm.addr.onkeydown = (event) => {
  if (event.key === 'Enter' && !localForm.verify.disabled) localForm.verify.click();
};
localForm.type.onchange = localFormReset;
localForm.verify.onclick = async () => {
  const host = localForm.addr.value.trim();
  localFormReset();
  localForm.verify.disabled = true;
  localForm.verify.setAttribute('aria-busy', 'true');
  localForm.hint.hidden = true;
  localForm.res.replaceChildren(node('p', 'status', t('settings.local.connecting', { addr: host })));
  let reply;
  try {
    reply = await deck.localMachineVerify(host, localForm.type.value);
  } catch (error) {
    reply = { error: 'failed', detail: String(error) };
  }
  localForm.verify.removeAttribute('aria-busy');
  localForm.verify.disabled = false;
  if (reply.error) return localFormError(reply.error, reply.detail);
  const { server } = reply;
  localFound = { host, kind: server.kind };
  const shown = server.models.slice(0, 8);
  const list = node('ul', 'found');
  for (const model of shown) {
    const item = node('li');
    item.append(node('span', '', model.name), node('span', 'path', localDetail(model)));
    list.append(item);
  }
  localForm.res.replaceChildren(node('p', 'dot dot--ok', t('settings.local.found', { server: SERVER_NAMES[server.kind], addr: server.addr, models: localCount(server) })), list);
  localForm.add.disabled = false;
};
localForm.add.onclick = async () => {
  localForm.add.disabled = true;
  localForm.add.setAttribute('aria-busy', 'true');
  let reply;
  try {
    reply = await deck.localMachineAdd(localFound.host, localFound.kind);
  } catch (error) {
    reply = { error: 'failed', detail: String(error) };
  }
  localForm.add.removeAttribute('aria-busy');
  if (reply.error) {
    localForm.add.disabled = false;
    return localFormError(reply.error, reply.detail);
  }
  localState.machines.push(reply.server);
  localForm.addr.value = '';
  localForm.verify.disabled = true;
  localFormClose();
  drawLocal();
  refreshAiChoices();
};
document.addEventListener('click', (event) => {
  if (event.target.closest('[data-pv-rescan], #pv-rescan')) loadLocalModels();
});

// Download models: search Hugging Face for GGUF repositories and download one through Ollama on this PC (local_models.rs). Ollama
// pulls hf.co/<repo>:<quantization> itself; Deck writes no model files, so without Ollama running here the buttons stay off.
const hfBox = { query: $('pv-hfq'), go: $('pv-hfgo'), result: $('pv-hfres') };
const recState = { loaded: false, loading: false, error: '', hardware: null, items: [] };
// "repo:quant" -> { state: 'busy' | 'done' | 'error', percent, message }
const pulls = new Map();
const pullBoxes = new Set();
let hfRun = 0;
const ollamaOn = () => localState.pc.some((server) => server.kind === 'ollama' && server.running);
const sizeLabel = (bytes) => `${new Intl.NumberFormat(currentLanguage(), { maximumFractionDigits: 1 }).format(bytes / 1e9)} GB`;
const pullKey = (repo, quant) => `${repo}:${quant}`;

function hfError(reply) {
  if (reply.error === 'timeout') return t('settings.local.hf.err.timeout');
  if (reply.error === 'refused' || reply.error === 'dns') return t('settings.local.hf.err.offline');
  if (reply.error === 'invalid') return t('settings.local.hf.err.invalid');
  return reply.detail || t('settings.local.hf.err.failed');
}

function pullError(reply) {
  if (reply.error === 'refused' || reply.error === 'timeout') return t('settings.local.dl.err.ollama');
  if (reply.error === 'invalid') return t('settings.local.hf.err.invalid');
  return reply.detail || t('settings.local.dl.err.failed');
}

// The download control of one row: the button; then progress with Cancel; then "Downloaded". An error shows under the row (`note`)
// with the button as Retry. `source` gives the chosen quantization, and for a search result whether its file list failed (and how to
// load it again) and the select that goes before the button.
function pullBox(group, className, repo, source) {
  const el = node('span', className);
  const note = node('p', 'row__warn row__warn--bad');
  const mark = icon('warn');
  mark.classList.add('icon--sm');
  const message = node('span');
  note.append(mark, message);
  const box = {
    group, el, note,
    render() {
      const quant = source.quant();
      const pull = quant ? pulls.get(pullKey(repo, quant)) : null;
      const lead = source.lead ? [source.lead] : [];
      note.hidden = pull?.state !== 'error';
      message.textContent = pull?.message ?? '';
      if (pull?.state === 'busy') {
        const cancel = node('button', 'btn btn--xs btn--ghost', t('common.cancel'));
        cancel.type = 'button';
        cancel.onclick = () => {
          cancel.disabled = true;
          deck.localPullCancel(repo, quant);
        };
        const progress = pull.percent === null ? t('settings.local.dl.starting') : t('settings.local.dl.progress', { percent: pull.percent });
        return el.replaceChildren(...lead, node('span', 'status', progress), cancel);
      }
      if (pull?.state === 'done') return el.replaceChildren(...lead, node('span', 'dot dot--ok', t('settings.local.dl.done')));
      const failed = source.failed?.();
      const button = node('button', 'btn btn--xs', failed || pull?.state === 'error' ? t('common.retry') : t('settings.local.dl.go'));
      button.type = 'button';
      button.disabled = failed ? false : !quant || !ollamaOn();
      button.onclick = () => (failed ? source.retry() : startPull(repo, quant));
      el.replaceChildren(...lead, button);
    },
  };
  pullBoxes.add(box);
  box.render();
  return box;
}

function renderPulls() {
  for (const box of pullBoxes) box.render();
}

function dropPullBoxes(group) {
  for (const box of pullBoxes) if (box.group === group) pullBoxes.delete(box);
}

async function startPull(repo, quant) {
  const key = pullKey(repo, quant);
  if (pulls.get(key)?.state === 'busy') return;
  pulls.set(key, { state: 'busy', percent: null });
  renderPulls();
  let reply;
  try {
    reply = await deck.localPull(repo, quant);
  } catch (error) {
    reply = { error: 'failed', detail: String(error) };
  }
  if (reply.ok) {
    pulls.set(key, { state: 'done' });
    loadLocalModels();
  } else if (reply.error === 'stopped') {
    pulls.delete(key);
  } else {
    pulls.set(key, { state: 'error', message: pullError(reply) });
  }
  renderPulls();
}

// Ollama reports each layer on its own; the model file is the big one, so only layers of 10 MB or more count.
deck.onLocalPull((key, status, completed, total) => {
  const pull = pulls.get(key);
  if (pull?.state !== 'busy' || total < 1e7) return;
  pull.percent = Math.max(pull.percent ?? 0, Math.min(100, Math.floor((completed * 100) / total)));
  renderPulls();
});

function skeletonRows(widths) {
  return widths.map((width) => {
    const row = node('div', 'skrow');
    const bar = node('span', 'sk');
    bar.style.width = width;
    row.append(bar);
    return row;
  });
}

function quantOption(file) {
  const option = new Option('', file.quant);
  option.append(node('span', '', file.quant), node('span', 'opt__meta', sizeLabel(file.size)));
  return option;
}

// A result's quantization select, filled from the repository's file list; Q4_K_M is the default, the usual size and quality balance.
async function fillQuants(row, run) {
  const { select } = row;
  const shown = node('button');
  shown.type = 'button';
  shown.append(node('selectedcontent'));
  row.state = 'loading';
  select.disabled = true;
  select.replaceChildren(shown, new Option(t('settings.local.dl.files-loading'), ''));
  renderPulls();
  let reply;
  try {
    reply = await deck.localHfFiles(row.repo);
  } catch (error) {
    reply = { error: 'failed', detail: String(error) };
  }
  if (run !== hfRun) return;
  if (reply.error || !reply.files.length) {
    row.state = reply.error ? 'failed' : 'none';
    select.replaceChildren(shown, new Option(t(reply.error ? 'settings.local.dl.files-failed' : 'settings.local.dl.files-none'), ''));
    return renderPulls();
  }
  row.state = 'ready';
  select.replaceChildren(shown, ...reply.files.map(quantOption));
  select.value = ['Q4_K_M', 'Q4_K_S', 'Q4_K_XL', 'UD-Q4_K_XL'].find((quant) => reply.files.some((file) => file.quant === quant)) ?? reply.files[0].quant;
  select.disabled = false;
  renderPulls();
}

function hfRow(repo, run) {
  const item = node('li');
  const name = node('span', 'path', repo.id);
  const compact = new Intl.NumberFormat(currentLanguage(), { notation: 'compact' }).format(repo.downloads);
  name.dataset.tip = t('settings.local.hf.downloads', { count: compact });
  const row = { repo: repo.id, state: 'loading', select: node('select') };
  row.select.setAttribute('aria-label', t('settings.local.dl.quant', { repo: repo.id }));
  row.select.onchange = renderPulls;
  const box = pullBox('hf', 'found__end', repo.id, {
    lead: row.select,
    quant: () => (row.state === 'ready' ? row.select.value : ''),
    failed: () => row.state === 'failed',
    retry: () => fillQuants(row, hfRun),
  });
  item.append(name, box.el, box.note);
  row.start = () => fillQuants(row, run);
  return [item, row];
}

function clearHf() {
  hfRun++;
  dropPullBoxes('hf');
  hfBox.result.replaceChildren();
  hfBox.go.removeAttribute('aria-busy');
  hfBox.go.disabled = !hfBox.query.value.trim();
}

async function searchHf() {
  const query = hfBox.query.value.trim();
  if (!query) return;
  const run = ++hfRun;
  dropPullBoxes('hf');
  hfBox.go.disabled = true;
  hfBox.go.setAttribute('aria-busy', 'true');
  hfBox.result.replaceChildren(...skeletonRows(['14rem', '12rem']));
  let reply;
  try {
    reply = await deck.localHfSearch(query);
  } catch (error) {
    reply = { error: 'failed', detail: String(error) };
  }
  if (run !== hfRun) return;
  hfBox.go.removeAttribute('aria-busy');
  hfBox.go.disabled = !hfBox.query.value.trim();
  if (reply.error) {
    const retry = node('button', 'btn btn--xs', t('common.retry'));
    retry.type = 'button';
    retry.onclick = searchHf;
    return hfBox.result.replaceChildren(localWarn(t('settings.local.hf.error', { error: hfError(reply) }), true), retry);
  }
  if (!reply.repos.length) return hfBox.result.replaceChildren(localHint(t('settings.local.hf.empty', { query })));
  const rows = reply.repos.map((repo) => hfRow(repo, run));
  const list = node('ul', 'found found--hf');
  list.append(...rows.map(([item]) => item));
  hfBox.result.replaceChildren(list);
  // Three file lists at a time: one request per repository.
  const queue = rows.map(([, row]) => row);
  Promise.all([0, 1, 2].map(async () => {
    while (queue.length && run === hfRun) await queue.shift().start();
  }));
}
hfBox.query.oninput = () => {
  if (hfBox.query.value) hfBox.go.disabled = !hfBox.query.value.trim();
  else clearHf();
};
hfBox.query.onkeydown = (event) => {
  if (event.key === 'Enter' && !hfBox.go.disabled) hfBox.go.click();
};
hfBox.go.onclick = searchHf;
hfBox.query.parentElement.querySelector('.search__clear').onclick = () => {
  hfBox.query.value = '';
  clearHf();
  hfBox.query.focus();
};

// Recommended for this PC: the hardware Deck reads for the performance suggestion, and the short fixed list of small models that fit it.
function recRow(item) {
  const fit = node('span', `chip chip--${item.fit === 'gpu' ? 'ok' : 'warn'}`, t(`settings.local.rec.fit.${item.fit}`));
  const sub = [node('span', '', t(`settings.local.rec.for.${item.note}`)), node('span', 'path', `~${sizeLabel(item.size)} · ${item.quant}`)];
  const box = pullBox('rec', '', item.repo, { quant: () => item.quant });
  return localRow(item.name, [fit], sub, [box.el], box.note);
}

function drawSpec() {
  const spec = $('pv-spec');
  const hardware = recState.hardware;
  spec.hidden = !hardware;
  if (!hardware) return;
  const gibibytes = (bytes) => Math.round(bytes / 2 ** 30);
  const parts = [hardware.gpu ? hardware.gpu : t('settings.local.hw.no-gpu')];
  if (hardware.vram) parts.push(t('settings.local.hw.vram', { gb: gibibytes(hardware.vram) }));
  if (hardware.ram) parts.push(t('settings.local.hw.ram', { gb: gibibytes(hardware.ram) }));
  spec.replaceChildren(localDot('dot--ok', t('settings.local.hw.detected')), `  ${parts.join(' · ')}`);
}

function drawDownload() {
  const state = recState.error ? 'error' : !recState.loaded ? 'loading' : recState.items.length ? 'normal' : 'empty';
  dropPullBoxes('rec');
  $('pv-rec').replaceChildren(...recState.items.map(recRow));
  localSt(localGroup('pv-rec'), state);
  $('pv-rec-error').textContent = recState.error;
  drawSpec();
  $('pv-need-ollama').hidden = ollamaOn() || (localState.loading && !localState.loaded);
  renderPulls();
}

async function loadRecommended() {
  if (recState.loading) return;
  recState.loading = true;
  recState.error = '';
  drawDownload();
  let reply;
  try {
    reply = await deck.localRecommended();
  } catch (error) {
    reply = { error: 'failed', detail: String(error) };
  }
  recState.loading = false;
  if (reply.error) {
    if (reply.detail) deck.debugLog('ui', `recommended models failed: ${reply.detail}`);
    recState.error = t('settings.local.rec.error');
  } else {
    Object.assign(recState, { loaded: true, hardware: reply.hardware, items: reply.items });
  }
  drawDownload();
}
$('pv-rec-retry').onclick = loadRecommended;

// The Deck AI features' selects offer each model of the servers that are on, after the Claude ones. A stored choice that no scan
// has listed yet shows by its name until one does.
function drawAiLocal() {
  const offered = localServers().filter((server) => server.running && !server.off)
    .flatMap((server) => server.models.filter((model) => !model.off).map((model) => [server, model]));
  for (const feature of Object.keys(AI_CHOICES)) {
    const select = $(`settings-ai-${feature}`);
    for (const option of select.querySelectorAll('option[data-local]')) option.remove();
    const stored = aiChoices[feature];
    const options = offered.map(([server, model]) => aiLocalOption(model.ref, model.name, t('settings.ai.local-model.hint', { server: SERVER_NAMES[server.kind], host: localHost(server) })));
    if (stored.includes('@') && !offered.some(([, model]) => model.ref === stored)) {
      const name = stored.slice(stored.indexOf('/') + 1);
      options.push(aiLocalOption(stored, name, SERVER_NAMES[stored.slice(0, stored.indexOf('@'))] ?? ''));
    }
    select.append(...options);
    select.value = stored;
  }
}
function aiLocalOption(value, name, hint) {
  const option = new Option('', value);
  option.dataset.local = '';
  const label = node('span', 'opt', name);
  label.append(node('small', '', hint));
  option.append(label, node('span', 'opt__meta', t('settings.ai.meta.local')));
  return option;
}
// The backend drops a choice whose model a scan no longer lists, so the selects follow what it answers.
async function refreshAiChoices() {
  try {
    const before = aiChoices.summaries;
    Object.assign(aiChoices, (await deck.aiModels()).models);
    if ((before === 'local') !== (aiChoices.summaries === 'local')) {
      syncSummarySettings();
      summaries.reset();
    }
  } catch (error) {
    deck.debugLog('ui', `ai models not refreshed: ${error}`);
  }
  drawAiLocal();
}

// Summaries had their own AI switch: a person who turned it on keeps Haiku.
async function loadAiModels() {
  try {
    const stored = await deck.aiModels();
    Object.assign(aiChoices, stored.models);
    aiFallback = stored.fallback;
    const old = localStorage.getItem('summaries.ai');
    if (old !== null) {
      localStorage.removeItem('summaries.ai');
      if (old === 'true' && aiChoices.summaries === 'local') {
        await deck.aiModelSet('summaries', 'haiku');
        aiChoices.summaries = 'haiku';
      }
    }
  } catch (error) {
    deck.debugLog('ui', `ai models not loaded: ${error}`);
  }
  drawAiModels();
  syncSummarySettings();
  if (aiChoices.summaries !== 'local') {
    summaries.reset();
    prefetchSummaries();
  }
}
loadAiModels();
for (const [item] of SUMMARY_ITEMS) {
  for (const radio of document.getElementsByName(`summary-${item}`)) {
    radio.onchange = () => {
      localStorage.setItem(`summary.${item}`, radio.value);
      summaries.reset();
      prefetchSummaries();
    };
  }
}
syncSummarySettings();
const summaryPreview = document.querySelector('.sumx');
// Each sample text swaps between its summary (set by i18n) and the original it stands for.
function drawSummaryPreview() {
  for (const row of summaryPreview.querySelectorAll('.sumx__row')) {
    const original = summaryPreview.dataset.mode === 'orig' || row.classList.contains('is-orig');
    for (const text of row.querySelectorAll('[data-o]')) {
      text.dataset.s ??= text.textContent;
      text.textContent = original ? text.dataset.o : text.dataset.s;
    }
  }
}
summaryPreview.addEventListener('change', (event) => {
  summaryPreview.dataset.mode = event.target.value;
  drawSummaryPreview();
});
$('summary-example-original').onclick = (event) => {
  const open = summaryPreview.querySelector('.sumx__row--fail').classList.toggle('is-orig');
  event.target.setAttribute('aria-pressed', open);
  event.target.textContent = t(open ? 'summary.show-summary' : 'summary.show-original');
  event.target.dataset.tip = t(open ? 'summary.show-summary.tip' : 'summary.show-original.tip');
  drawSummaryPreview();
};

function cardBlock(label, text) {
  const block = node('div');
  block.append(node('div', 'card__label', label), node('pre', '', text));
  return block;
}

function copyFromCard(text) {
  return (button) => navigator.clipboard.writeText(text).then(
    () => {
      button.textContent = t('info.card.copied');
      button.disabled = true;
      delete button.parentElement.markup; // The next redraw brings the button back.
    },
    (error) => {
      deck.debugLog('ui', `copy failed: ${error}`);
      showUndo(t('earlier.copy-failed'), null, true);
    },
  );
}

function cardButton(act, label, run, tone) {
  const button = node('button', tone ? `btn btn--${tone}` : 'btn', label);
  button.type = 'button';
  button.dataset.act = act;
  button.onclick = () => run(button);
  return button;
}

// A refresh redraws the open card: unchanged parts stay as they are and every box keeps its scroll position.
function drawCard() {
  const data = cardRow.card();
  if (card.dataset.row !== cardRow.dataset.card) card.replaceChildren();
  card.dataset.row = cardRow.dataset.card;
  const top = card.scrollTop;
  const label = (box) => box.previousSibling.textContent;
  const scrolled = new Map([...card.querySelectorAll('pre')].map((box) => [label(box), box.scrollTop]));
  const head = node('div', 'card__head');
  const heading = node('strong', 'card__title', data.title);
  // A muted line on what the item is about, under its title; it fits one line like the title does, or as needed takes one or two.
  let about = null;
  if (data.item && data.about && summaries.enabled() && summaries.ai() && summaries.mode('descriptions') !== 'off') {
    about = node('span', 'card__about');
    summaryTitle(about, 'descriptions', data.about, 'about');
  }
  if (data.item) {
    // The row's slot: the heading shows the row's summary, from one request, so both say the same; a narrower box asks both for fewer.
    summaryTitle(heading, data.item, data.title);
    // The header is cut to one line; list rows get no tip, since this card is their full view.
    heading.dataset.tip = [data.title, about && !about.classList.contains('is-quiet') && about.textContent].filter(Boolean).join('\n');
  }
  head.append(statusMark(data.state, data.status), heading);
  if (cardPinned) {
    const close = node('button', 'card__close');
    close.type = 'button';
    close.dataset.act = 'close';
    close.setAttribute('aria-label', t('common.close'));
    const mark = icon('x');
    mark.classList.add('icon--sm');
    close.append(mark);
    close.onclick = () => closeCard(true);
    head.append(close);
  }
  if (about) head.append(about);
  const sub = node('span', 'card__sub');
  sub.append(typeChip(...data.type), node('span', data.bad ? 'is-bad' : '', data.sub));
  head.append(sub);
  const body = node('div', 'card__body');
  if (data.why) {
    const why = node('div', 'card__why');
    const text = node('span');
    text.append(data.why);
    fitTimer ||= setTimeout(fitTitles, 60);
    why.append(statusMark('failed', t('info.failed.label')), text);
    body.append(why);
  }
  if (data.cmd) body.append(cardBlock(t('task.command'), data.cmd));
  if (data.rows.length) {
    const list = node('dl');
    for (const [name, value] of data.rows) list.append(node('dt', '', name), node('dd', '', value));
    body.append(list);
  }
  if (data.out) body.append(data.outItem ? summaryBlock(data) : cardBlock(data.outLabel, data.out));
  const parts = [head];
  if (body.childElementCount) {
    const shown = card.querySelector(':scope > .card__body');
    if (shown) patchChildren(shown, [...body.childNodes]);
    parts.push(shown ?? body);
  }
  if (!cardPinned) {
    const foot = node('div', 'card__foot');
    const pin = icon('pin');
    pin.classList.add('icon--sm');
    foot.append(pin, data.hint ?? t('info.card.click'));
    parts.push(foot);
  } else if (data.actions.length) {
    const bar = node('div', 'card__acts');
    // A kept button runs the action of the row's current data.
    bar.append(...data.actions.map(([act, text, , tone]) => cardButton(act, text,
      (button) => cardRow.card().actions.find(([name]) => name === act)?.[2](button), tone)));
    parts.push(bar);
  }
  patchChildren(card, parts);
  for (const box of card.querySelectorAll('pre')) box.scrollTop = scrolled.get(label(box)) ?? 0;
  card.scrollTop = top;
}

// To the left of its row, or to the right when the window has no room there.
function placeCard() {
  const row = cardRow.getBoundingClientRect();
  const { offsetWidth: width, offsetHeight: height } = card;
  const pad = 8;
  const left = row.left - width - pad >= pad ? row.left - width - pad : Math.min(row.right + pad, innerWidth - width - pad);
  card.style.left = `${Math.max(pad, left)}px`;
  card.style.top = `${Math.max(pad, Math.min(row.top - pad, innerHeight - height - pad))}px`;
}

function releaseRow() {
  if (!cardRow) return;
  cardRow.classList.remove('is-tip', 'is-pinned');
  rowControl(cardRow)?.setAttribute('aria-expanded', 'false');
}

function openCard(row, pinned) {
  clearTimeout(cardTimer);
  releaseRow();
  cardRow = row;
  cardPinned = pinned;
  drawCard();
  card.classList.toggle('is-pinned', pinned);
  card.setAttribute('role', pinned ? 'dialog' : 'tooltip');
  card.setAttribute('aria-label', card.querySelector('.card__title').textContent);
  // A row in a modal dialog keeps its card inside it: anything outside a modal is inert.
  const host = row.closest('dialog') ?? document.body;
  if (card.parentElement !== host) host.append(card);
  if (!card.matches(':popover-open')) card.showPopover();
  row.classList.add(pinned ? 'is-pinned' : 'is-tip');
  rowControl(row)?.setAttribute('aria-expanded', String(pinned));
  placeCard();
  card.classList.add('is-on');
}

function closeCard(refocus = false) {
  clearTimeout(cardTimer);
  const row = cardRow;
  releaseRow();
  cardRow = null;
  cardPinned = false;
  card.dataset.row = ''; // The next card starts from the top.
  card.classList.remove('is-on', 'is-pinned');
  if (card.matches(':popover-open')) card.hidePopover();
  if (refocus && row) rowControl(row)?.focus();
}

// Swaps in only the nodes that differ from what the parent shows, so the rest keep their scroll, focus and animations.
// markup is a node as it was built, before hover or focus marked it.
function patchChildren(parent, next) {
  const markup = (child) => (child.markup ??= child.outerHTML ?? `#${child.textContent}`);
  const cardRows = (child) => (child.matches?.('[data-card]') ? [child] : [...(child.querySelectorAll?.('[data-card]') ?? [])]);
  const old = [...parent.childNodes];
  const kept = next.map((child) => {
    const built = markup(child); // Cached now, even when nothing shows yet.
    const at = old.findIndex((entry) => markup(entry) === built);
    if (at < 0) return child;
    const [entry] = old.splice(at, 1);
    // A kept row opens its card with the new data.
    const fresh = cardRows(child);
    cardRows(entry).forEach((row, index) => { row.card = fresh[index].card; });
    return entry;
  });
  for (const child of old) child.remove();
  kept.forEach((child, index) => {
    if (parent.childNodes[index] !== child) parent.insertBefore(child, parent.childNodes[index] ?? null);
  });
}

// The lists are refreshed every few seconds: focus and the open card follow their row.
function replaceRows(list, items) {
  const focused = list.contains(document.activeElement) ? document.activeElement.closest('[data-card]')?.dataset.card : null;
  const act = card.contains(document.activeElement) ? document.activeElement.dataset.act : null;
  patchChildren(list, items);
  const find = (root, key) => [...root.querySelectorAll('[data-card]')].find((row) => row.dataset.card === key);
  if (focused && !list.contains(document.activeElement)) {
    const row = find(list, focused);
    if (row) rowControl(row)?.focus();
  }
  if (!cardRow) return;
  if (cardRow.isConnected) {
    if (!list.contains(cardRow)) return;
    drawCard();
    placeCard();
    if (act && !card.contains(document.activeElement)) card.querySelector(`[data-act="${act}"]`)?.focus();
    return;
  }
  const row = find(document, cardRow.dataset.card);
  // A row may reappear in a list redrawn next, so only a row still gone after the whole redraw closes its card.
  if (!row) return queueMicrotask(() => cardRow && !cardRow.isConnected && closeCard());
  openCard(row, cardPinned);
  if (act) card.querySelector(`[data-act="${act}"]`)?.focus();
}

document.addEventListener('pointerover', (event) => {
  if (cardPinned || card.contains(event.target)) return;
  const row = event.target.closest('[data-card]');
  const end = event.target.closest('.end');
  if (row && row === cardRow && !end) return;
  closeCard();
  if (row && !end) cardTimer = setTimeout(() => row.isConnected && openCard(row, false), CARD_DELAY);
});
document.documentElement.addEventListener('pointerleave', () => cardPinned || closeCard());
document.addEventListener('focusin', (event) => {
  if (cardPinned || card.contains(event.target)) return;
  const row = event.target.closest('[data-card]');
  if (row && event.target.matches(':focus-visible:not(.end)')) openCard(row, false);
  else if (cardRow) closeCard();
});
document.addEventListener('click', (event) => {
  if (card.contains(event.target)) return;
  const row = event.target.closest('[data-card]');
  if (row && !event.target.closest('.end')) {
    if (cardPinned && cardRow === row) closeCard();
    else openCard(row, true);
  } else if (cardPinned) closeCard();
});
document.addEventListener('keydown', (event) => {
  if (event.key !== 'Escape' || !cardRow) return;
  if (document.querySelector('dialog:modal') && !cardRow.closest('dialog')) return;
  if (cardPinned) event.preventDefault();
  closeCard(cardPinned);
});
document.addEventListener('scroll', (event) => {
  if (!cardRow || !event.target.contains?.(cardRow)) return;
  if (cardPinned) placeCard();
  else closeCard();
}, true);

function taskCauseChip(cause) {
  return TASK_CAUSES.includes(cause) ? node('span', 'tag tag--cause', failureLabels.causes[cause]) : null;
}

// Every failed try, from frugal 0.28.6 on; a job with no end logged was marked failed after 35 minutes.
function whyFailed(task) {
  const tries = task.failures ?? [];
  const stopped = task.status === 'cancelled' || task.status === 'interrupted';
  if (!isFailed(task) && !tries.length && !(stopped && task.result)) return '';
  if (!tries.length && !task.result) return t('task.no-end');
  const details = node('span', '', stopped ? t('task.why-stopped') : !isFailed(task) ? t('task.why-retried') : checkFailed(task) ? t('task.why-check-failed') : t('task.why-failed'));
  const full = `why:${task.key}`;
  details.dataset.wrap = full;
  let summarized = false;
  const reasonText = (cause, text) => {
    const short = summaries.view(cause === 'account' ? 'errors' : 'failures', text, wrapped.has(full));
    summarized ||= short !== text;
    return shownInFull.has(full) ? text : short;
  };
  // A job can end with only its result logged, which is then the reason.
  if (!tries.length) details.append('\n', reasonText(task.cause, task.result));
  for (const f of tries) {
    details.append('\n- ');
    const cause = taskCauseChip(f.cause);
    if (cause) details.append(cause, ' ');
    const account = accountLabel(f.account);
    details.append(t('task.failure-detail', {
      account: f.model ? t('task.account-model', { account, model: f.model }) : account,
      duration: taskSpan(f.seconds), code: f.exit, reason: reasonText(f.cause, f.reason),
    }));
  }
  if (summarized) details.append('\n', originalLink(full));
  return details;
}

function infoTime(at) {
  return Number.isFinite(at) ? new Date(at).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' }) : '';
}

// An activity row: status mark, title, an optional meta line under it and an optional value at its end.
function actRow(key, state, status, title, { meta, end, bad } = {}) {
  const row = node('button', meta ? 'act' : 'act act--cmd');
  row.type = 'button';
  row.dataset.card = key;
  row.setAttribute('aria-expanded', 'false');
  const main = node('span', 'act__main');
  main.append(node('span', 'act__t', title));
  if (meta) {
    const line = node('span', 'act__m');
    line.append(...meta);
    main.append(line);
  }
  row.append(statusMark(state, status), main);
  if (end) row.append(node('span', bad ? 'act__end r' : 'act__end', end));
  return row;
}

function taskRow(task, twoLine = false) {
  const local = isLocal(task);
  const state = taskState(task);
  const status = stateLabel(state, task);
  const account = taskAccount(task);
  const title = activityTitle(task);
  const seconds = task.running && task.updatedAt ? Math.round((Date.now() - task.updatedAt) / 1000) : task.seconds;
  const cost = task.cost != null && t('common.cost-usd', { amount: task.cost.toFixed(2) });
  // A run job is a command frugal ran on this computer, with no model or account: its own chip, not Delegate plus Local.
  const type = /:agent-[^:]+\.jsonl$/.test(task.key) ? 'subagent' : task.kind === 'run' ? 'run' : 'delegate';
  const typeLabel = t(`info.task.type.${type}`);
  let row;
  if (twoLine) {
    const wrong = state === 'failed' || state === 'timeout' || state === 'changed';
    const rest = [type !== 'run' && account, cost, taskSpan(seconds) || infoTime(task.updatedAt)].filter(Boolean).join(' · ');
    row = actRow(task.key, state, status, title, { meta: [typeChip(type, typeLabel), ...(wrong ? [node('span', 'r', status), rest ? ' · ' : ''] : []), rest] });
  } else {
    row = actRow(task.key, state, status, title, { end: [local ? t('info.local.label') : account, taskSpan(seconds)].filter(Boolean).join(' · ') });
  }
  const item = taskItem(task, type === 'delegate');
  row.summary = [item, title];
  summaryTitle(row.querySelector('.act__t'), item, title);
  row.card = () => {
    const tokens = task.tokens && tp('task.tokens', task.tokens, { count: compact.format(task.tokens) });
    const chat = task.chat && currentIndex?.sessions?.find((s) => s.id === task.chat)?.title;
    return {
      state, status, title, item, type: [type, typeLabel],
      outItem: task.cause === 'account' && isFailed(task) ? 'errors' : 'results',
      outKey: `out:${task.key}`,
      sub: [taskStatus(task), taskSpan(seconds)].filter(Boolean).join(' · '),
      bad: isFailed(task),
      why: whyFailed(task),
      about: activityAbout(task),
      cmd: task.check,
      rows: [
        [t('info.task'), !task.check && task.description !== title && task.description],
        [t('mcp.add.type.label'), task.kind],
        [t('task.level'), task.level],
        [t('clean.col.account'), task.kind === 'run' && !task.account ? t('task.ran-here') : account],
        [t('account.model.label'), task.model],
        [t('task.spend'), [tokens, cost].filter(Boolean).join(', ')],
        [t('task.chat'), chat],
        [t('task.when'), task.updatedAt && new Date(task.updatedAt).toLocaleString()],
      ].filter(([, value]) => value),
      out: task.result,
      outLabel: t('info.card.result'),
      actions: [
        task.check && ['copy', t('info.card.copy-command'), copyFromCard(task.check)],
        task.result && ['copy-result', t('info.card.copy-result'), copyFromCard(task.result)],
      ].filter(Boolean),
    };
  };
  return row;
}

const ACTIVITY_SHOWN = 5;
let infoTasks = [];
let infoCommands = [];
let infoTasksExpanded = false;
let infoCommandsExpanded = false;
let infoMonitorsExpanded = false;
const isRunningCommand = (command) => command.status === 'running' || command.status === 'background';
const BACKGROUND_SHELLS = ['Bash', 'PowerShell', 'Agent', 'MCP'];
// An agent or MCP task may already have a subagent transcript or a delegate job.
const inTasks = (command) => command.taskId && (command.shell === 'Agent' || command.shell === 'MCP')
  && infoTasks.some((task) => task.key.endsWith(`:agent-${command.taskId}.jsonl`) || task.key.endsWith(`:${command.taskId}`));

function activityMore(id, remaining, expanded, label = 'sidebar.show-more') {
  const more = $(`${id}-more`);
  more.hidden = remaining <= 0;
  const mark = icon('chevron-down');
  mark.classList.add('icon--sm');
  if (!more.hidden) patchChildren(more, [document.createTextNode(expanded ? t('sidebar.show-less') : tp(label, remaining)), mark]);
  more.setAttribute('aria-expanded', String(expanded));
}
// A section's sum at the end of its title: what needs a look in bold, then the total.
function sectionSum(id, strong, rest) {
  patchChildren($(`${id}-sum`), [strong && node('b', '', strong), strong && rest && ' · ', rest].filter(Boolean)
    .map((part) => (typeof part === 'string' ? document.createTextNode(part) : part)));
}

function drawSubagents(tasks, commands) {
  infoTasks = tasks;
  const items = tasks.map((task) => ({
    task, running: TASK_RANK[taskState(task)] === 0, at: task.updatedAt ?? 0,
  }));
  for (const command of commands) {
    if (command.background !== true || !BACKGROUND_SHELLS.includes(command.shell) || inTasks(command)) continue;
    items.push({ command, running: isRunningCommand(command), at: Date.parse(command.at) || 0 });
  }
  items.sort((a, b) => b.running - a.running || b.at - a.at);
  drawActivitySection('info-tasks', items, infoTasksExpanded, ({ task, command }) => task ? taskRow(task, true) : commandRow(command), 'info.tasks.more');
  const running = items.filter((item) => item.running).length;
  sectionSum('info-tasks', running && t('info.sum.running', { count: running }), String(items.length));
}
$('info-tasks-more').onclick = () => {
  infoTasksExpanded = !infoTasksExpanded;
  drawSubagents(infoTasks, infoCommands);
};

const CHIP_TYPE = { Bash: 'bash', PowerShell: 'ps', MCP: 'mcp', Agent: 'subagent' };
function commandRow(command) {
  const state = ['running', 'failed', 'timeout', 'interrupted', 'background', 'stopped', 'killed'].includes(command.status) ? command.status : 'done';
  const status = state === 'failed' && command.exit != null ? t('info.status.exit', { code: command.exit }) : TASK_STATUS[state];
  const at = Date.parse(command.at);
  const time = infoTime(at);
  const title = activityTitle(command);
  const monitor = command.shell === 'Monitor';
  const type = monitor ? ['monitor', t('info.task.type.monitor')]
    : CHIP_TYPE[command.shell] ? [CHIP_TYPE[command.shell], t(`info.task.type.${command.shell.toLowerCase()}`)]
    : ['proc', command.shell];
  const mark = monitor && state === 'running' ? 'live' : state;
  const key = commandKey(command);
  const failed = state === 'failed' && command.exit != null;
  const row = monitor
    ? actRow(key, mark, status, title, { meta: [command.event || status], end: isRunningCommand(command) ? t('sidebar.age.now') : time })
    : command.background === true
      ? actRow(key, mark, status, title, { meta: [typeChip(...type), [state !== 'done' && status, time].filter(Boolean).join(' · ')] })
      : actRow(key, mark, status, title, { end: failed ? t('info.card.exit', { code: command.exit }) : time, bad: failed });
  const item = commandItem(command);
  summaryTitle(row.querySelector('.act__t'), item, title);
  row.card = () => ({
    state: mark, status, title, item, type,
    sub: [status, time].filter(Boolean).join(' · '),
    bad: state === 'failed' || state === 'timeout',
    about: activityAbout(command),
    cmd: command.command,
    rows: [
      [t('info.commands.event'), command.event],
      [t('info.commands.task-id'), command.taskId],
      [t('info.commands.output'), command.output],
      [t('task.when'), time && new Date(at).toLocaleString()],
    ].filter(([, value]) => value),
    out: command.detail,
    outLabel: t('info.card.output'),
    actions: [
      command.command && ['copy', t('info.card.copy-command'), copyFromCard(command.command)],
      command.output && ['open', t('info.card.open-output'), () => deck.openLink(command.output)],
    ].filter(Boolean),
  });
  return row;
}
function drawActivitySection(id, items, expanded, row, label) {
  const list = $(`${id}-list`);
  const section = list.closest('details');
  section.hidden = !items.length;
  if (section.open) replaceRows(list, items.slice(0, expanded ? items.length : ACTIVITY_SHOWN).map((item) => listItem(row(item))));
  activityMore(id, items.length - ACTIVITY_SHOWN, expanded, label);
}

function drawCommands(commands) {
  infoCommands = commands;
  const newestFirst = [...commands].reverse();
  const monitors = newestFirst.filter((command) => command.shell === 'Monitor')
    .sort((a, b) => isRunningCommand(b) - isRunningCommand(a) || (Date.parse(b.at) || 0) - (Date.parse(a.at) || 0));
  const history = newestFirst.filter((command) => command.background !== true && command.shell !== 'Monitor')
    .sort((a, b) => isRunningCommand(b) - isRunningCommand(a));
  drawActivitySection('info-monitors', monitors, infoMonitorsExpanded, commandRow);
  drawActivitySection('info-commands', history, infoCommandsExpanded, commandRow, 'info.commands.more');
  const live = monitors.filter(isRunningCommand).length;
  sectionSum('info-monitors', live && t('info.sum.live', { count: live }), String(monitors.length));
  sectionSum('info-commands', '', String(history.length));
}
$('info-monitors-more').onclick = () => {
  infoMonitorsExpanded = !infoMonitorsExpanded;
  drawCommands(infoCommands);
};
$('info-commands-more').onclick = () => {
  infoCommandsExpanded = !infoCommandsExpanded;
  drawCommands(infoCommands);
};

// 0 idle to 3 heavy: the value's colour stands in for a bar.
const LOAD_STEPS = { cpu: [1, 10, 25], gpu: [1, 10, 25], ram: [100 * 1024 ** 2, 500 * 1024 ** 2, 1024 ** 3] };
const loadLevel = (kind, value) => LOAD_STEPS[kind].filter((step) => value >= step).length;

let procSort = 'cpu';
let procListOpen = true;
let procData = null;
const procValue = (proc, kind) => (kind === 'ram' ? proc.ram_bytes : kind === 'gpu' ? proc.gpu_pct ?? 0 : proc.cpu_pct);
const procText = (kind, value) => (kind === 'ram' ? sizeText(value, 1024) : t('common.percent', { percent: Math.round(value) }));
const procName = (kind) => t(`info.procs.${kind}.label`);

function procRow(chat, proc) {
  const row = node('li', proc.background ? 'proc is-left' : 'proc');
  row.dataset.card = `proc:${proc.pid}:${proc.started_ms}`;
  row.dataset.process = `${proc.pid}:${proc.started_ms}`;
  const title = proc.name.replace(/\.exe$/i, '');
  const main = node('button', 'act__main');
  main.type = 'button';
  main.setAttribute('aria-expanded', 'false');
  main.append(node('span', 'act__t', title), node('span', 'act__m', proc.name));
  const value = procValue(proc, procSort);
  row.append(main, node('span', `proc__v lv-${loadLevel(procSort, value)}`, procText(procSort, value)));
  const canEnd = !proc.is_chat && !/^claude\.exe$/i.test(proc.name) && Boolean(proc.started_ms);
  const end = node(canEnd ? 'button' : 'span', canEnd ? 'end' : 'lock');
  const mark = icon(canEnd ? 'x' : 'lock');
  mark.classList.add('icon--sm');
  end.append(mark);
  if (canEnd) {
    end.type = 'button';
    end.setAttribute('aria-label', `${t('info.procs.end.action')}: ${proc.name}`);
    end.dataset.tip = t('info.procs.end.action');
    end.onclick = () => endProcess(chat, proc);
  } else {
    end.setAttribute('role', 'img');
    end.setAttribute('aria-label', t('info.procs.kept'));
  }
  row.append(end);
  row.card = () => ({
    state: 'live', status: t('chat.state.running'), title, type: ['proc', proc.name],
    sub: proc.started_ms ? t('info.procs.since', { time: infoTime(proc.started_ms) }) : '',
    cmd: proc.cmd,
    rows: [
      [t('info.procs.pid.label'), String(proc.pid)],
      ...['cpu', 'ram', 'gpu'].filter((kind) => kind !== 'gpu' || proc.gpu_pct != null).map((kind) => [procName(kind), procText(kind, procValue(proc, kind))]),
    ],
    hint: canEnd ? t('info.procs.end.hint') : t('info.procs.kept.hint'),
    actions: [
      proc.cmd && ['copy', t('info.card.copy-command'), copyFromCard(proc.cmd)],
      canEnd && ['end', t('info.procs.end.action'), () => {
        closeCard();
        endProcess(chat, proc);
      }, 'bad'],
    ].filter(Boolean),
  });
  return row;
}
function drawProcs(chat, data) {
  const { processes, totals } = data;
  procData = { chat, data };
  if (procSort === 'gpu' && totals.gpu_pct == null) procSort = 'cpu';
  const total = { cpu: totals.cpu_pct, ram: totals.ram_bytes, gpu: totals.gpu_pct };
  const res = $('info-procs-res');
  res.hidden = !processes.length;
  for (const button of res.children) {
    const kind = button.dataset.k;
    button.hidden = total[kind] == null;
    button.setAttribute('aria-expanded', String(procListOpen && kind === procSort));
    if (button.hidden) continue;
    const text = procText(kind, total[kind]);
    button.querySelector('span').textContent = text;
    button.setAttribute('aria-label', `${procName(kind)} ${text}`);
    button.dataset.tip = t('info.procs.sort.tip', { name: procName(kind), value: text });
  }
  $('info-procs-plist').hidden = !procListOpen;
  const sorted = [...processes].sort((a, b) => procValue(b, procSort) - procValue(a, procSort));
  const here = sorted.filter((proc) => !proc.background);
  const background = sorted.filter((proc) => proc.background);
  replaceRows($('info-procs-list'), processes.length ? here.map((proc) => procRow(chat, proc)) : [listItem(emptyState(t('info.procs.empty')))]);
  $('info-procs-left').hidden = !background.length;
  replaceRows($('info-procs-background'), background.map((proc) => procRow(chat, proc)));
  const end = $('info-procs-end');
  end.textContent = t('info.procs.end-all', { count: background.length });
  end.disabled = end.getAttribute('aria-busy') === 'true';
  if (!background.length) $('info-procs-confirm').hidden = true;
  $('info-procs-confirm-text').textContent = tp('info.procs.background.text', background.length);
  $('info-procs-go').onclick = () => {
    $('info-procs-confirm').hidden = true;
    endBackground(chat, background);
  };
  // What runs here first, then what wants a look.
  $('info-procs-sum').replaceChildren(t('info.sum.here', { count: here.length }), ...(background.length ? [' · ', node('b', '', t('info.sum.background', { count: background.length }))] : []));
}
function clearProcs() {
  procData = null;
  $('info-procs-res').hidden = true;
  $('info-procs-left').hidden = true;
  $('info-procs-confirm').hidden = true;
  $('info-procs-plist').hidden = false;
  $('info-procs-list').replaceChildren();
  $('info-procs-background').replaceChildren();
  $('info-procs-sum').replaceChildren();
}
for (const button of $('info-procs-res').children) {
  button.onclick = () => {
    procListOpen = button.dataset.k !== procSort || !procListOpen;
    procSort = button.dataset.k;
    if (procData) drawProcs(procData.chat, procData.data);
  };
}
$('info-procs-end').onclick = () => {
  $('info-procs-confirm').hidden = false;
  $('info-procs-cancel').focus();
};
$('info-procs-cancel').onclick = () => {
  $('info-procs-confirm').hidden = true;
  $('info-procs-end').focus();
};

let procsPolling;
let procsFailed = false;
const procsVisible = (generation) => !document.hidden && generation === infoGeneration && !$('info-panel').hidden && $('info-procs').open;
async function refreshProcs(chat, generation) {
  if (!procsVisible(generation) || procsPolling === generation) return;
  if (chat.state === 'exited' || chat.state === 'error') {
    drawProcs(chat, { processes: [], totals: { cpu_pct: 0, ram_bytes: 0 } });
    return;
  }
  if (procsFailed) return;
  const list = $('info-procs-list');
  if (!list.childElementCount) list.replaceChildren(listItem(loadingState()));
  if (chat.state === 'starting') return;
  procsPolling = generation;
  try {
    const data = await deck.processes(chat.id);
    if (procsVisible(generation) && !$('confirm-dialog').open) drawProcs(chat, data);
  } catch (error) {
    if (!procsVisible(generation) || $('confirm-dialog').open) return;
    procsFailed = true;
    clearProcs();
    list.replaceChildren(listItem(emptyState(t('info.procs.error', { error }), () => {
      procsFailed = false;
      list.replaceChildren();
      refreshProcs(chat, generation);
    })));
  } finally {
    if (procsPolling === generation) procsPolling = undefined;
  }
}
async function endProcess(chat, proc) {
  const text = t('info.procs.end.text', { name: proc.name, pid: proc.pid });
  if (await askConfirm(t('info.procs.end.title', { name: proc.name }), text, t('info.procs.end.action'), true)) endProcesses(chat, [proc]);
}
async function endBackground(chat, procs) {
  const end = $('info-procs-end');
  end.disabled = true;
  end.setAttribute('aria-busy', 'true');
  await endProcesses(chat, procs, true);
  end.removeAttribute('aria-busy');
  end.disabled = false;
}
// The kill refuses the chat's root and rechecks each pid and start time, so a reused pid is never ended.
async function endProcesses(chat, procs, report = false) {
  const generation = infoGeneration;
  let failure = '';
  let ended = 0;
  for (const proc of procs) {
    try {
      await deck.processKill(chat.id, proc.pid, proc.started_ms);
      ended++;
    } catch (error) {
      failure ||= t('info.procs.end.failed', { name: proc.name, error });
    }
  }
  if (infoChatId === chat.id && generation === infoGeneration) {
    showStatus('info-procs-status', failure || (report ? tp('info.procs.background.done', ended) : ''), Boolean(failure));
    refreshProcs(chat, generation);
  }
}
$('info-procs').ontoggle = () => {
  const chat = chats.get(infoChatId);
  if (chat) refreshProcs(chat, infoGeneration);
};
// The details sections the user left open or closed, kept across restarts.
const INFO_SECTIONS = ['info-chat', 'info-subagents', 'info-monitors', 'info-commands', 'info-procs'];
try {
  const saved = JSON.parse(localStorage.getItem('infoSections')) ?? {};
  for (const id of INFO_SECTIONS) if (typeof saved[id] === 'boolean') $(id).open = saved[id];
} catch { /* Storage blocked or the saved value is broken: keep the defaults. */ }
for (const id of INFO_SECTIONS) {
  $(id).addEventListener('toggle', () => {
    if (infoChatId && $(id).open && !document.hidden) {
      if (id === 'info-chat') drawInfo(chats.get(infoChatId));
      if (id === 'info-subagents') drawSubagents(infoTasks, infoCommands);
      if (id === 'info-monitors' || id === 'info-commands') drawCommands(infoCommands);
    }
    if (id === 'info-chat') startInfoElapsed();
    try {
      localStorage.setItem('infoSections', JSON.stringify(Object.fromEntries(INFO_SECTIONS.map((section) => [section, $(section).open]))));
    } catch { /* Storage blocked: the state lasts this run only. */ }
  });
}

function syncInfoPanel() {
  const chat = chats.get(activeId);
  const open = infoPanelOpen && Boolean(chat);
  $('info-panel').hidden = !open;
  $('info-resize').hidden = !open;
  const label = open ? t('info.hide') : t('info.show');
  $('info-toggle').dataset.tip = label;
  $('info-toggle').setAttribute('aria-label', label);
  $('info-toggle').setAttribute('aria-expanded', String(open));
  if (open) drawInfo(chat);
  const id = open ? chat.id : null;
  if (infoChatId === id) return;
  infoChatId = id;
  const generation = ++infoGeneration;
  clearInterval(infoElapsedClock);
  clearInterval(infoAgentsClock);
  infoTasksExpanded = false;
  infoCommandsExpanded = false;
  infoMonitorsExpanded = false;
  closeCard();
  drawSubagents([], []);
  drawCommands([]);
  procsFailed = false;
  clearProcs();
  showStatus('info-procs-status', '');
  if (!open) {
    infoRefresh = undefined;
    const details = $('info-details');
    details.replaceChildren();
    details.owner = null;
    return;
  }
  let polling = false;
  let snapshot;
  infoRefresh = async () => {
    if (document.hidden || generation !== infoGeneration) return;
    refreshProcs(chat, generation);
    if (polling) return;
    polling = true;
    try {
      const [agents, commands] = await Promise.all([deck.subagents(chat.id, chat.cwd), deck.commands(chat.id, chat.cwd)]);
      if (!document.hidden && generation === infoGeneration) {
        const next = JSON.stringify([agents, commands]);
        if (next === snapshot) return;
        snapshot = next;
        drawSubagents(agents, commands);
        drawCommands(commands);
        noticeFailures(chat, agents, commands);
      }
    } catch {
      if (!document.hidden && generation === infoGeneration) {
        snapshot = undefined;
        drawSubagents([], []);
        drawCommands([]);
      }
    } finally {
      polling = false;
    }
  };
  startInfoElapsed();
  startInfoClock();
}

$('info-toggle').onclick = () => {
  infoPanelOpen = !infoPanelOpen;
  try {
    localStorage.setItem('infoPanel', infoPanelOpen ? 'open' : 'closed');
  } catch {}
  syncInfoPanel();
};
syncInfoPanel();

// The earlier sessions of a chat that took over its tab: a read-only panel above the terminal, the newest one first.
// Older ones load as the top of the panel comes into view. Text goes in as textContent, never as markup.
function showEarlier(chat) {
  const panel = node('section', 'earlier');
  panel.setAttribute('aria-label', t('earlier.label'));
  const top = node('div', 'earlier__top');
  // The observer watches this, not the status row: a hidden element never intersects, so older sessions would stop loading.
  const sentinel = node('div', 'earlier__sentinel');
  // Older sessions go in after the status row, so this marker stays at the bottom, right above the terminal.
  panel.append(sentinel, top, node('div', 'earlier__now', t('earlier.now')));
  chat.shell.prepend(panel);
  const earlier = { panel, top, sentinel, next: chat.chain.length - 1, loading: false };
  // Within a screen of the top, the next older session loads; observing again after each load asks again while it is still near.
  earlier.observer = new IntersectionObserver((entries) => {
    if (entries.some((entry) => entry.isIntersecting)) loadEarlier(chat);
  }, { root: chat.shell, rootMargin: '300px 0px 0px 0px' });
  chat.earlier = earlier;
  followTerminal(chat);
  wireCite(chat, panel);
  loadEarlier(chat);
}

function updateHistory(chat, chain) {
  if (chain.length === (chat.chain?.length ?? 0) && chain.every((id, i) => id === chat.chain[i])) return;
  chat.chain = chain;
  saveOpenChats();
  if (!chat.showHistory) return;
  if (!chat.shell) {
    const focused = chat.el.contains(document.activeElement);
    const shell = node('div', 'chat-scroll');
    shell.hidden = chat.el.hidden;
    chat.el.before(shell);
    shell.append(chat.el);
    chat.el.hidden = false;
    chat.root = chat.shell = shell;
    showEarlier(chat);
    if (focused) chat.term.focus();
    return;
  }
  const { earlier } = chat;
  earlier.observer.unobserve(earlier.sentinel);
  for (const section of earlier.panel.querySelectorAll(':scope > .earlier__session')) section.remove();
  earlier.panel.hidden = !chain.length;
  earlier.next = chain.length - 1;
  earlier.loading = false;
  if (chain.length) loadEarlier(chat);
  else {
    chat.fromBottom = 0;
    backToTerminal(chat);
  }
  syncTerminalButton();
}

// How far a history chat's shell is scrolled up from showing its terminal in full.
const fromEnd = (shell) => shell.scrollHeight - shell.scrollTop - shell.clientHeight;

function syncTerminalButton() {
  const chat = chats.get(activeId);
  $('to-terminal').hidden = !chat?.shell || fromEnd(chat.shell) < chat.el.offsetHeight;
}

function backToTerminal(chat) {
  if (!chat.shell) return;
  chat.shell.scrollTop = chat.shell.scrollHeight;
  chat.earlier.atEnd = true;
}

$('to-terminal').onclick = () => {
  const chat = chats.get(activeId);
  if (!chat) return;
  backToTerminal(chat);
  chat.term.focus();
};

// The wheel scrolls the terminal's own buffer first, then the shell, and the other way round on the way back; the terminal never changes size.
// This listens in the capture phase: xterm 6 scrolls its buffer before it asks attachCustomWheelEventHandler, so that handler cannot hold it back.
function followTerminal(chat) {
  const { el, shell, term, earlier } = chat;
  earlier.atEnd = true;
  // Only scrolling up leaves the end: a terminal or panel that grows in the same frame as a scroll moves the end, not the reader.
  let lastTop = shell.scrollTop;
  shell.addEventListener('scroll', () => {
    if (fromEnd(shell) < 1) earlier.atEnd = true;
    else if (shell.scrollTop < lastTop) earlier.atEnd = false;
    lastTop = shell.scrollTop;
    syncTerminalButton();
  });
  // A resize or reflow keeps a shell that was at the end there.
  earlier.resize = new ResizeObserver(() => {
    if (chat.root.hidden) return;
    if (earlier.atEnd) shell.scrollTop = shell.scrollHeight;
    syncTerminalButton();
  });
  earlier.resize.observe(el);
  earlier.resize.observe(earlier.panel);
  earlier.resize.observe(shell);
  // The alternate screen and mouse tracking leave the scrolling to Claude Code: the wheel goes to it until a wheel-up no longer changes the screen.
  const ownScroll = () => term.buffer.active.type === 'alternate' || term.modes.mouseTrackingMode !== 'none';
  // Only the top third: a wheel-up that scrolls moves every row, while the spinner, tool timers and prompt below change without scrolling.
  const screenOf = () => {
    const buf = term.buffer.active;
    const rows = [];
    for (let y = 0; y < Math.max(1, Math.floor(term.rows / 3)); y++) rows.push(buf.getLine(buf.viewportY + y)?.translateToString(true) ?? '');
    return rows.join('\n');
  };
  const probeTop = () => {
    if (earlier.probing) return;
    const before = screenOf();
    earlier.probing = setTimeout(() => {
      earlier.probing = null;
      if (screenOf() === before) {
        earlier.stuck = true;
        earlier.snap = before;
      }
    }, 200);
  };
  // Output that moves the transcript means it is not at its top any more.
  term.onWriteParsed(() => {
    if (earlier.stuck && screenOf() !== earlier.snap) earlier.stuck = false;
  });
  el.addEventListener('wheel', (event) => {
    if (!event.deltaY || event.ctrlKey || event.shiftKey || !term.element.contains(event.target)) return;
    if (event.deltaY > 0) earlier.stuck = false;
    if (fromEnd(shell) < 1) {
      if (event.deltaY > 0) return;
      // The normal buffer's viewportY is 0 at the top of its scrollback.
      if (!ownScroll() ? term.buffer.active.viewportY > 0 : !earlier.stuck) {
        if (ownScroll()) probeTop();
        return;
      }
    }
    event.preventDefault();
    event.stopPropagation();
    const unit = event.deltaMode === 1 ? el.clientHeight / term.rows : event.deltaMode === 2 ? shell.clientHeight : 1;
    shell.scrollTop += event.deltaY * unit;
  }, { capture: true, passive: false });
  term.onKey(() => backToTerminal(chat));
}

const QUOTE_MAX = 600;
// One line without control characters, so a quoted transcript cannot end the bracketed paste or send the prompt.
function quoteOf(text) {
  const chars = Array.from(text.replace(/[\s\x00-\x1f\x7f-\x9f]+/g, ' ').trim());
  return chars.length > QUOTE_MAX ? `${chars.slice(0, QUOTE_MAX).join('')}\u2026` : chars.join('');
}

function citeEarlier(chat, section, who, text) {
  if (chat.state !== 'running') return showUndo(t('error.chat-not-live'), null, true);
  chat.term.paste(`Earlier message (session from ${section.dataset.date || 'an unknown date'}, ${who}): "${quoteOf(text)}" Full transcript: "${section.dataset.path}" `);
  backToTerminal(chat);
  chat.term.focus();
}

function copyEarlier(text) {
  navigator.clipboard.writeText(text).then(
    () => showUndo(t('settings.debug.copied'), null, true),
    (error) => {
      deck.debugLog('history', `copy failed: ${error}`);
      showUndo(t('earlier.copy-failed'), null, true);
    },
  );
}

// Open the earlier session in its own tab.
async function openEarlier(id) {
  try {
    const session = currentIndex?.sessions.find((s) => s.id === id) ?? (await deck.getAllSessions([id]))[0];
    if (session) return resumeSession(session);
  } catch (error) {
    deck.debugLog('history', `${id}: could not open: ${error}`);
  }
  showUndo(t('error.transcript-missing'), null, true);
}

const earlierWho = (row) => (row?.classList.contains('earlier__msg--user') ? 'You' : row?.classList.contains('earlier__msg--event') ? 'System event' : 'Claude');

function earlierButton(className, name, label, run) {
  const button = node('button', `btn btn--icon btn--ghost ${className}`);
  button.type = 'button';
  button.setAttribute('aria-label', label);
  button.dataset.tip = label;
  button.append(icon(name));
  button.onclick = run;
  return button;
}

// A right-click, the menu key or Shift+F10 on a message or on selected text; the last two arrive as the same contextmenu event.
function wireCite(chat, panel) {
  panel.addEventListener('contextmenu', (event) => {
    event.preventDefault();
    const selection = getSelection();
    const range = !selection.isCollapsed && selection.rangeCount ? selection.getRangeAt(0) : null;
    const selected = range && panel.contains(range.commonAncestorContainer) && range.intersectsNode(event.target) ? selection.toString().trim() : '';
    const row = event.target.closest('[data-uuid]') ?? (selected ? [...panel.querySelectorAll('[data-uuid]')].find((each) => range.intersectsNode(each)) : null);
    // A selection outside every message, as in the handoff prompt, belongs to the session around it.
    const section = (row ?? event.target).closest('.earlier__session');
    if (!section || (!row && !selected)) return;
    const text = selected || (earlierRaw.get(row) ?? row.textContent);
    const who = earlierWho(row);
    openMenu(event.clientX, event.clientY, [
      { label: t('earlier.cite'), run: () => citeEarlier(chat, section, who, text) },
      { label: t('earlier.copy'), run: () => copyEarlier(text) },
      { label: t('earlier.open'), run: () => openEarlier(section.dataset.session) },
    ], row ?? undefined);
  });
  // The buttons that float over a message do what its menu does.
  panel.addEventListener('click', (event) => {
    const act = event.target.closest('[data-act]');
    if (!act) return;
    const row = act.closest('[data-uuid]');
    if (act.dataset.act === 'copy') copyEarlier(earlierRaw.get(row));
    else citeEarlier(chat, row.closest('.earlier__session'), earlierWho(row), earlierRaw.get(row));
  });
}

function earlierStatus(earlier, text, retry) {
  earlier.top.replaceChildren();
  earlier.top.hidden = !text;
  if (!text) return;
  earlier.top.append(node('p', 'earlier__note', text));
  if (retry) {
    const button = node('button', 'btn', t('common.retry'));
    button.type = 'button';
    button.onclick = retry;
    earlier.top.append(button);
  }
}

async function loadEarlier(chat) {
  const { earlier, shell, chain } = chat;
  if (earlier.loading || earlier.next < 0) return;
  earlier.loading = true;
  earlier.observer.unobserve(earlier.sentinel);
  const at = earlier.next;
  earlierStatus(earlier, t('common.loading'));
  try {
    const following = chain[at + 1] ?? chat.id;
    // The prompt the next session opened with is what the handoff passed on; the open tab knows its own.
    const [session, opening] = await Promise.all([
      deck.sessionTranscript(chain[at]),
      following === chat.id && chat.handoffPrompt ? chat.handoffPrompt : deck.sessionTranscript(following, 1).then((next) => next.messages[0]?.text ?? '', () => ''),
    ]);
    if (chain !== chat.chain || chats.get(chat.id) !== chat) return;
    const before = shell.scrollHeight;
    earlier.top.after(earlierSession(chain[at], session, opening));
    earlier.next = at - 1;
    // The first load shows the terminal in full; later ones add above what is on screen, which stays where it is.
    if (at === chain.length - 1 && !chat.root.hidden) shell.scrollTop = shell.scrollHeight;
    else if (!chat.root.hidden) shell.scrollTop += shell.scrollHeight - before;
    earlierStatus(earlier, '');
    if (earlier.next >= 0) earlier.observer.observe(earlier.sentinel);
  } catch (error) {
    if (chain !== chat.chain || chats.get(chat.id) !== chat) return;
    deck.debugLog('history', `${chain[at]}: could not load: ${error}`);
    earlierStatus(earlier, t('earlier.error'), () => loadEarlier(chat));
  } finally {
    if (chain === chat.chain) earlier.loading = false;
  }
}

// The markdown tree as DOM nodes. Text goes in as text nodes, never as markup, and a link shows its address instead of opening it.
function inlineNodes(items) {
  const out = [];
  for (const item of items) {
    if (item.type === 'text') out.push(document.createTextNode(item.text));
    else if (item.type === 'code') out.push(node('code', 'md__code', item.text));
    else if (item.type === 'link') {
      const link = node('span', 'md__link');
      link.append(...inlineNodes(item.children));
      out.push(link);
      if (link.textContent !== item.url) out.push(node('span', 'md__url', ` (${item.url})`));
    } else {
      const mark = node(item.type);
      mark.append(...inlineNodes(item.children));
      out.push(mark);
    }
  }
  return out;
}

function blockNodes(blocks) {
  return blocks.map((block) => {
    let element;
    if (block.type === 'p') {
      element = node('p', 'md__p');
      element.append(...inlineNodes(block.inline));
    } else if (block.type === 'h') {
      element = node('h4', `md__h md__h--${block.level}`);
      element.append(...inlineNodes(block.inline));
    } else if (block.type === 'code' || block.type === 'pre') {
      element = node('pre', 'md__pre');
      element.append(node('code', '', block.text));
    } else if (block.type === 'quote') {
      element = node('blockquote', 'md__quote');
      element.append(...blockNodes(block.blocks));
    } else {
      element = node(block.type, 'md__list');
      if (block.type === 'ol' && block.start > 1) element.start = block.start;
      for (const item of block.items) {
        const entry = node('li');
        entry.append(...inlineNodes(item.inline), ...blockNodes(item.blocks));
        element.append(entry);
      }
    }
    return element;
  });
}

function renderMarkdown(text) {
  const element = node('div', 'md');
  element.append(...blockNodes(parseMarkdown(text)));
  return element;
}

const messageClock = new Intl.DateTimeFormat('en-US', { hour: '2-digit', minute: '2-digit', hourCycle: 'h23' });
const clockOf = (time) => (time && !Number.isNaN(Date.parse(time)) ? messageClock.format(new Date(time)) : '');
// The raw markdown of each message row, which a cite or a copy quotes instead of the rendered text.
const earlierRaw = new WeakMap();
const TOOL_ICON = { Read: 'file', Write: 'file', Edit: 'pen', MultiEdit: 'pen', NotebookEdit: 'pen', Grep: 'search', Glob: 'search', Bash: 'terminal', PowerShell: 'terminal' };
// A tool line reads "Name file", "Name: argument" or just "Name"; any other shape is all argument.
const toolParts = (text) => {
  const [, name = '', arg = text] = /^([A-Za-z][\w.-]*)(?::?\s+|$)([\s\S]*)$/.exec(text) ?? [];
  return { name, arg };
};
// What the harness injected, not what anyone typed: its icon, and the label of a background task by its status.
const EVENT_ICON = { task: 'tasks', bash: 'terminal', 'command-output': 'terminal', interrupt: 'cancel' };
const TASK_LABEL = { completed: 'earlier.task-completed', failed: 'earlier.task-failed', stopped: 'earlier.task-stopped', killed: 'earlier.task-stopped' };

function eventRow(message) {
  const { kind, status, title = '', text = '' } = message;
  const row = node('div', `earlier__msg earlier__msg--event earlier__msg--${kind}`);
  if (status) row.dataset.status = status;
  const head = node('div', 'earlier__event');
  head.append(icon(EVENT_ICON[kind] ?? 'terminal'));
  const label = kind === 'task' ? [t(TASK_LABEL[status] ?? 'earlier.task'), message.id].filter(Boolean).join(' \u00b7 ') : kind === 'command-output' ? t('earlier.command-output') : '';
  if (label) head.append(node('span', 'earlier__event-label', label));
  const line = kind === 'bash' ? `$ ${title}`.trimEnd() : title;
  if (line) {
    const span = node('span', 'earlier__event-title', line);
    span.dataset.tip = line;
    head.append(span);
  }
  row.append(head);
  if (text) {
    const details = node('details', 'earlier__event-body');
    const summary = node('summary', '', t('earlier.output'));
    summary.append(disclosure());
    details.append(summary, node('pre', '', text));
    row.append(details);
  }
  earlierRaw.set(row, [line, text].filter(Boolean).join('\n'));
  return row;
}

function earlierRow(message) {
  const row = message.role === 'event' ? eventRow(message) : node('div', `earlier__msg earlier__msg--${message.role}`);
  row.dataset.uuid = message.uuid ?? '';
  row.tabIndex = 0;
  if (message.role === 'event') return row;
  earlierRaw.set(row, message.text);
  if (message.role === 'tool') {
    const { name, arg } = toolParts(message.text);
    row.dataset.tip = message.text;
    row.append(icon(TOOL_ICON[name] ?? 'tools'), node('span', 'earlier__tool-name', name), node('span', 'earlier__tool-arg', arg));
    return row;
  }
  if (message.kind === 'command') {
    row.classList.add('earlier__msg--command');
    row.append(node('code', 'earlier__command', message.text));
  } else row.append(renderMarkdown(message.text));
  const acts = node('div', 'earlier__acts');
  for (const [act, name, label] of [['cite', 'quote', t('earlier.cite')], ['copy', 'copy', t('earlier.copy')]]) {
    const button = earlierButton('earlier__act', name, label);
    button.dataset.act = act;
    acts.append(button);
  }
  row.append(acts);
  return row;
}

// A run of tool calls, folded: how many, how many of each tool, and the list.
function earlierTools(messages) {
  const details = node('details', 'earlier__tools');
  const summary = node('summary');
  const kinds = new Map();
  for (const { text } of messages) {
    const { name } = toolParts(text);
    if (name) kinds.set(name, (kinds.get(name) ?? 0) + 1);
  }
  const chips = node('span', 'earlier__kinds');
  chips.append(...[...kinds].map(([name, count]) => node('span', 'earlier__kind', `${name} ${count}`)));
  summary.append(disclosure(), node('span', 'earlier__count', tp('earlier.tools', messages.length)), chips);
  const list = node('div', 'earlier__toollist');
  list.append(...messages.map(earlierRow));
  details.append(summary, list);
  return details;
}

// Messages in turns: a run from one sender shares an avatar and a label. Tool calls belong to Claude and fold together, and an event sits inside the turn around it.
function earlierTurn(who, messages) {
  const turn = node('div', `earlier__turn earlier__turn--${who}`);
  const name = t(who === 'user' ? 'earlier.you' : 'earlier.claude');
  const avatar = node('span', 'earlier__avatar', who === 'user' ? Array.from(name)[0] : undefined);
  avatar.setAttribute('aria-hidden', 'true');
  if (who !== 'user') avatar.append(icon('sparkle'));
  const label = node('div', 'earlier__who');
  label.append(node('span', 'earlier__name', name));
  const time = clockOf(messages.find((message) => message.time)?.time);
  if (time) label.append(node('span', 'earlier__time', time));
  const body = node('div', 'earlier__body');
  for (let i = 0; i < messages.length;) {
    if (messages[i].role !== 'tool') {
      body.append(earlierRow(messages[i++]));
      continue;
    }
    const from = i;
    while (i < messages.length && messages[i].role === 'tool') i++;
    body.append(earlierTools(messages.slice(from, i)));
  }
  turn.append(avatar, label, body);
  return turn;
}

function earlierSession(id, { path, messages, model }, opening) {
  const section = node('div', 'earlier__session');
  const started = messages.find((message) => message.time)?.time;
  const date = started ? resetExact.format(new Date(started)) : '';
  Object.assign(section.dataset, { session: id, path, date });
  const head = node('h3', 'earlier__head');
  if (date) head.append(node('span', '', date));
  if (date && model) head.append(node('span', 'earlier__dot'));
  if (model) head.append(node('span', 'earlier__model', model));
  head.append(earlierButton('earlier__open', 'external', t('earlier.open'), () => openEarlier(id)));
  section.append(head);
  if (!messages.length) section.append(node('p', 'earlier__note', t('earlier.empty')));
  let who = null;
  let run = [];
  const endTurn = () => {
    if (run.length) section.append(earlierTurn(who, run));
    run = [];
  };
  for (const message of messages) {
    // An event never opens a turn, so it never gets a sender label of its own.
    if (message.role === 'event' && !run.length) {
      section.append(earlierRow(message));
      continue;
    }
    const sender = message.role === 'event' ? who : message.role === 'user' ? 'user' : 'assistant';
    if (sender !== who) endTurn();
    who = sender;
    run.push(message);
  }
  endTurn();
  const card = node('div', 'earlier__card');
  const title = node('div', 'earlier__card-head');
  title.append(icon('handoff'), node('span', '', t('earlier.continued')));
  card.append(title);
  if (opening) {
    const details = node('details');
    const summary = node('summary');
    summary.append(disclosure(), t('earlier.prompt'));
    details.append(summary, node('pre', '', opening));
    card.append(details);
  }
  section.append(card);
  return section;
}

// A chat's controls at the end of the bottom bar: attach, dictate, the editor and send.
function makeDock(chat) {
  const mic = node('div', 'term-mic');
  const record = node('button', 'term-mic__record');
  record.type = 'button';
  const wave = node('canvas', 'term-mic__wave');
  wave.width = 128; // Twice the CSS size, so the bars stay sharp on scaled displays.
  wave.height = 40;
  record.append(icon('mic'), wave, node('span', 'term-mic__text'));
  record.onclick = () => (recording?.chat === chat ? stopDictation() : voiceMode() === 'off' ? micMenu(chat) : toggleDictation(chat));
  const more = node('button', 'term-mic__more');
  more.type = 'button';
  more.append(icon('chevron'));
  more.dataset.tip = t('voice.options');
  more.setAttribute('aria-label', t('voice.options'));
  more.onclick = () => micMenu(chat);
  mic.append(record, more);
  const dock = node('div', 'foot__slot');
  const dockButton = (name, tip, run, classes = 'btn btn--icon btn--ghost') => {
    const button = node('button', `${classes} dock__btn`);
    button.type = 'button';
    button.append(icon(name));
    button.dataset.tip = tip;
    button.setAttribute('aria-label', tip);
    button.onclick = () => {
      if (run() !== false) chat.term.focus();
    };
    return button;
  };
  const edit = dockButton('pen', t('prompt.edit.tip'), () => {
    // An editor already open keeps its text; the pen only returns to it.
    if (chat.editPanel) {
      chat.editPanel.querySelector('textarea').focus();
      return false;
    }
    holdOutput(chat);
    deck.input(chat.id, '\x07');
  });
  const send = dockButton('send', t('prompt.send.tip'), () => deck.input(chat.id, '\r'), 'btn btn--accent send');
  send.append(node('span', '', t('prompt.send.label')));
  edit.dataset.kbd = 'Ctrl+G';
  send.dataset.kbd = 'Enter';
  const attachFiles = dockButton('attach', t('readout.attach.tip'), () => {
    deck.pickFiles().then((files) => attach(chat, files));
  });
  dock.append(node('span', 'sep'), attachFiles, mic, edit, send);
  chat.mic = mic;
  chat.dock = dock;
  chat.pen = edit;
  $('dock-slot').append(dock);
  drawChat(chat);
}

async function toggleBypass(chat) {
  if (!chat.bypassOn && !await askBypass()) return;
  if (!chat.bypassOn && chat.adminOn && !await acceptBoth()) return;
  const previous = chat.bypassOn;
  chat.bypassOn = !previous;
  drawChat(chat);
  const result = await switchChatProcess(chat, { id: chat.id, accountId: chat.account, cols: chat.cols, rows: chat.rows, bypass: chat.bypassOn, admin: chat.adminOn });
  if (result.error) {
    chat.bypassOn = previous;
    chat.error = result.error;
    render();
    if (result.stopped) return;
    setTimeout(() => {
      if (chat.error !== result.error) return;
      chat.error = null;
      render();
    }, 5000);
  }
}

async function toggleAdmin(chat) {
  if (!await askAdmin() || (chat.bypassOn && !await acceptBoth())) return;
  chat.adminOn = true;
  drawChat(chat);
  const result = await switchChatProcess(chat, { id: chat.id, accountId: chat.account, cols: chat.cols, rows: chat.rows, bypass: chat.bypassOn, admin: true });
  if (result.error) {
    chat.adminOn = false;
    chat.error = result.error;
    render();
    if (result.stopped) return;
    setTimeout(() => {
      if (chat.error !== result.error) return;
      chat.error = null;
      render();
    }, 5000);
  }
}

function drawChat(chat) {
  drawInfo(chat);
  if (chat.mic) drawMic(chat, chat.state === 'running' || chat.state === 'starting');
}

const VOICE_MODES = [['off', t('voice.off')], ['local', t('settings.voice.input.local')], ['anthropic', t('voice.anthropic')]];

async function setVoiceMode(choice) {
  if (VOICE_NOTICES[choice] && !await askConfirm(...VOICE_NOTICES[choice])) return false;
  localStorage.setItem('voiceMode', choice);
  showVoiceOptions();
  checkVoice();
  return true;
}

// Opens above the voice control: the voice mode, and for local dictation the microphone to record from.
async function micMenu(chat) {
  const mode = voiceMode();
  const items = [];
  for (const [value, label] of VOICE_MODES) items.push({ label, checked: mode === value, run: () => value !== mode && setVoiceMode(value) });
  if (mode === 'local') {
    const inputs = (await navigator.mediaDevices.enumerateDevices()).filter((device) => device.kind === 'audioinput' && device.deviceId !== 'default' && device.deviceId !== 'communications');
    items.push({ label: t('voice.default-microphone'), checked: !voiceDevice(), run: () => localStorage.removeItem('voiceDevice') });
    inputs.forEach((device, index) => items.push({ label: device.label || t('voice.microphone', { number: index + 1 }), checked: voiceDevice() === device.deviceId, run: () => localStorage.setItem('voiceDevice', device.deviceId) }));
  }
  items.push({ label: t('voice.settings'), run: () => openSettings('voice') });
  const box = chat.mic.getBoundingClientRect();
  openMenu(box.right, box.top, items, chat.mic.querySelector('.term-mic__more'));
  menu.style.left = `${Math.max(8, box.right - menu.offsetWidth)}px`;
  menu.style.top = `${Math.max(8, box.top - menu.offsetHeight - 4)}px`;
}

function drawMic(chat, running) {
  const mode = voiceMode();
  const busy = mode === 'off' ? null : chat.voice;
  const state = mode === 'off' ? 'off' : busy === 'listening' ? 'listening' : busy ? 'busy' : mode === 'local' && voiceReady === false ? 'missing' : 'ready';
  const tip = {
    off: t('voice.off-tip'),
    missing: t('voice.missing-tip', { model: voiceModel() }),
    listening: t('voice.recording-tip'),
    busy: busy === 'transcribing' ? t('voice.transcribing')
      : chat.voicePercent == null ? t('voice.downloading') : t('voice.download-progress', { percent: chat.voicePercent }),
    ready: mode === 'local' ? t('voice.record-local-tip')
      : chat.voiceOn ? t('voice.record-anthropic-tip')
      : t('voice.restart-tip'),
  }[state];
  chat.mic.dataset.state = state;
  chat.mic.hidden = !chat.account;
  chat.dock.hidden = !chat.account || chat.id !== activeId;
  chat.pen.setAttribute('aria-pressed', String(Boolean(chat.editPanel)));
  for (const button of chat.dock.querySelectorAll('.dock__btn')) button.disabled = !running;
  chat.mic.toggleAttribute('data-idle', state !== 'listening' && !running);
  const record = chat.mic.querySelector('.term-mic__record');
  record.disabled = state === 'busy' || (state !== 'off' && state !== 'listening' && !running);
  record.querySelector('use').setAttribute('href', state === 'off' ? '#i-mic-off' : '#i-mic');
  record.querySelector('.term-mic__text').textContent = state === 'busy' ? tip : '';
  record.dataset.tip = tip;
  record.setAttribute('aria-label', tip);
}

// Output is held while the prompt editor is open, so the terminal keeps its last screen under the panel.
// A Ctrl+G that opens no editor releases it after a moment.
function holdOutput(chat, timeout = 1500) {
  chat.held ??= [];
  clearTimeout(chat.holdTimer);
  chat.holdTimer = timeout ? setTimeout(() => releaseOutput(chat), timeout) : null;
}

function releaseOutput(chat) {
  clearTimeout(chat.holdTimer);
  const held = chat.held;
  chat.held = null;
  if (held?.length) chat.term.write(held.join(''), () => answerTrustPrompt(chat));
}

// One attached file as a chip, shared by the prompt editor and the handoff box.
function attachItem(file, thumbs, onRemove) {
  const item = node('li', 'attach');
  item.dataset.tip = file;
  // A file with no thumbnail keeps the paper clip.
  const clip = icon('attach');
  clip.classList.add('icon--sm');
  if (!thumbs.has(file)) thumbs.set(file, deck.thumbnail(file));
  thumbs.get(file).then((url) => {
    if (url) clip.replaceWith(Object.assign(node('img', 'attach__thumb'), { alt: '', src: url }));
  });
  const name = folderName(file);
  const remove = node('button', 'btn btn--icon btn--ghost attach__remove');
  remove.type = 'button';
  const cross = icon('x');
  cross.classList.add('icon--sm');
  remove.append(cross);
  remove.setAttribute('aria-label', t('prompt.remove-file', { name }));
  remove.onclick = onRemove;
  item.append(clip, node('span', 'attach__name', name), remove);
  return item;
}

// The paths of the files in a paste, or null for a paste of text.
function pastedPaths(event) {
  const list = [...event.clipboardData.files];
  if (!list.length || event.clipboardData.getData('text/plain')) return null;
  event.preventDefault();
  // A screenshot has no path, so the Deck saves it to a file Claude Code can read.
  return Promise.all(list.map(async (file) => deck.pathForFile(file) || deck.savePasted(new Uint8Array(await file.arrayBuffer()), file.type)))
    .then((paths) => paths.filter(Boolean));
}

// A box inside the stage takes its own drops: the stage's drop would paste the files into the terminal.
function acceptDrop(box, add, accepts = () => true) {
  box.addEventListener('dragover', (event) => {
    if (!accepts() || !event.dataTransfer.types.includes('Files')) return;
    event.preventDefault();
    event.stopPropagation();
    event.dataTransfer.dropEffect = 'copy';
    box.classList.add('is-drop');
  });
  box.addEventListener('dragleave', (event) => {
    if (!box.contains(event.relatedTarget)) box.classList.remove('is-drop');
  });
  box.addEventListener('drop', (event) => {
    box.classList.remove('is-drop');
    if (!accepts() || !event.dataTransfer.files.length) return;
    event.preventDefault();
    event.stopPropagation();
    add([...event.dataTransfer.files].map((file) => deck.pathForFile(file)).filter(Boolean));
  });
}

// Claude Code opens $VISUAL on a Ctrl+G prompt file; the Deck shows it here instead of an OS editor.
// The response stays open until Save ends it, so the panel replaces itself when Claude opens again.
function promptPanel(chat, text) {
  chat.editPanel?.remove();
  chat.editPanel = null;
  const form = node('form', 'editor');
  form.setAttribute('aria-label', t('prompt.edit.label'));
  const area = node('textarea');
  area.setAttribute('aria-label', t('prompt.edit.label'));
  area.spellcheck = false;
  area.value = text;
  const files = node('ul', 'editor__files');
  files.setAttribute('aria-label', t('prompt.attachments'));
  const thumbs = new Map();
  const fileItem = (file) => attachItem(file, thumbs, () => {
    const mention = mentionOf(file);
    const start = area.value.indexOf(mention);
    if (start < 0) return;
    area.focus();
    area.setSelectionRange(start, start + mention.length + (area.value[start + mention.length] === ' ' ? 1 : 0));
    document.execCommand('delete');
  });
  const drawFiles = () => {
    const paths = [...new Set([...area.value.matchAll(MENTION)].map((match) => match[1]))];
    files.hidden = !paths.length;
    files.replaceChildren(...paths.map(fileItem));
  };
  const insertFiles = (paths) => {
    if (!paths.length) return;
    area.focus();
    insertText(area, `${paths.map(mentionOf).join(' ')} `);
  };
  area.addEventListener('input', drawFiles);
  area.addEventListener('paste', async (event) => {
    const paths = pastedPaths(event);
    if (paths) insertFiles(await paths);
  });
  acceptDrop(form, insertFiles);
  const actions = node('div', 'editor__foot');
  const mic = node('button', 'btn btn--icon btn--ghost editor__mic');
  mic.type = 'button';
  mic.append(icon('mic'));
  mic.setAttribute('aria-pressed', 'false');
  const micTip = voiceMode() === 'anthropic' ? t('prompt.dictate-anthropic-tip') : t('prompt.dictate-tip');
  mic.dataset.tip = micTip;
  mic.setAttribute('aria-label', micTip);
  // Anthropic voice needs a chat launched with it, and that restart would drop this edit.
  mic.hidden = voiceMode() === 'off' || (voiceMode() === 'anthropic' && !chat.voiceOn);
  mic.onclick = () => toggleDictation(chat, area);
  const tools = node('div', 'editor__end');
  tools.append(mic);
  actions.append(files, node('span', '', t('prompt.save-hint', { keys: shortcutOf('send') })), tools);
  const cancel = node('button', 'btn btn--ghost', t('common.cancel'));
  cancel.type = 'button';
  cancel.dataset.tip = t('prompt.discard-tip');
  cancel.dataset.kbd = 'Esc';
  const save = node('button', 'btn btn--accent', t('common.save'));
  save.type = 'submit';
  save.dataset.tip = t('prompt.save-tip');
  save.dataset.kbd = 'send';
  tools.append(cancel, save);
  const done = (text) => {
    deck.saveEdit(chat.id, text);
    if (chat.editPanel === form) chat.editPanel = null;
    form.remove();
    drawChat(chat);
    releaseOutput(chat);
    if (chat.id === activeId) chat.term.focus();
  };
  cancel.onclick = () => done(null);
  form.onsubmit = (event) => {
    event.preventDefault();
    if (isFrugalSettingsCommand(area.value)) {
      done(null);
      openSettings('frugal');
      return;
    }
    done(area.value);
  };
  form.addEventListener('keydown', (event) => {
    if (matchesShortcut(event, 'send')) {
      event.preventDefault();
      form.onsubmit(event);
    } else if (event.key === 'Escape') {
      event.preventDefault();
      cancel.click();
    }
  });
  form.append(area, actions);
  drawFiles();
  chat.editPanel = form;
  form.hidden = chat.id !== activeId;
  $('editor-slot').append(form);
  drawChat(chat);
  area.focus();
}

// Files go into the prompt file as @"path": the [Image #n] swap happens only on a paste into the TUI (test 2).
const MENTION = /@"([^"]+)"/g;
const mentionOf = (file) => `@"${file}"`;

// execCommand keeps the insert on the textarea's own undo stack, so Ctrl+Z takes it back.
function insertText(area, text) {
  if (document.execCommand('insertText', false, text)) return;
  area.setRangeText(text, area.selectionStart, area.selectionEnd, 'end');
  area.dispatchEvent(new Event('input'));
}

deck.onEdit((id, text) => {
  // A chat the renderer does not hold can never be saved or cancelled by the user.
  const chat = chats.get(id);
  if (!chat) return deck.saveEdit(id, null);
  holdOutput(chat, 0);
  promptPanel(chat, text);
});

deck.onOpen((_id, target) => {
  if (target === 'settings:frugal') openSettings('frugal');
});

// A workspace is saved on the chat's session once the index lists it (renderSessions).
function startChat(cwd, group, space) {
  if (cwd) openChat({ id: crypto.randomUUID(), cwd, name: t('bar.new.label'), resume: false, group, space });
}

const sessionsById = (sessions) => new Map(sessions?.map((session) => [session.id, session]));

function resumeSession(session, saved = []) {
  const { id, cwd, title } = session;
  if (chats.has(id)) return activate(id);
  const sessions = sessionsById(currentIndex?.sessions);
  if (!sessions.has(id)) sessions.set(id, session);
  const history = indexedHistory(sessions, id);
  const chain = [...new Set(saved.filter((earlier) => earlier !== id))];
  openChat({ id, cwd, name: title, resume: true, chain: history?.length >= chain.length ? history : chain });
  if (history) return;

  const chat = chats.get(id);
  const savedChain = chat.chain;
  deck.getAllSessions().then((all) => {
    if (chats.get(id) !== chat || chat.chain !== savedChain) return;
    const chain = indexedHistory(sessionsById(all), id);
    if (chain?.length > (savedChain?.length ?? 0)) updateHistory(chat, chain);
  }).catch((error) => deck.debugLog('history', `${id}: could not read chain: ${error}`));
}

function reconcileHistory(chat, sessions) {
  const session = sessions.get(chat.id);
  if (session && chat.detach) {
    rulesRoots.add(chat.id);
    deck.chainRulesRoot(chat.id).then(loadExtChains);
    delete chat.detach;
  }
  if (chat.linkFrom && session && !chat.linking && (sessions.has(chat.linkFrom) || session.parentId === chat.linkFrom)) {
    chat.linking = true;
    Promise.resolve(deck.link(chat.id, chat.linkFrom)).catch((error) => {
      delete chat.linking;
      deck.debugLog('chat', `Could not link ${chat.id} to ${chat.linkFrom}: ${error}`);
    });
  }
  if (chat.linking && session?.parentId === chat.linkFrom) {
    delete chat.linkFrom;
    delete chat.linking;
  }
  const parent = chat.linkFrom;
  const chain = indexedHistory(sessions, parent ?? chat.id);
  if (!chain) return false;
  if (parent) chain.push(parent);
  if (!parent || chain.length >= (chat.chain?.length ?? 0)) updateHistory(chat, chain.filter((id) => id !== chat.id));
  return true;
}

function refreshHistories(index, open = [...chats.values()]) {
  const sessions = sessionsById(index?.sessions);
  const missing = open.filter((chat) => (chat.linkFrom || sessions.has(chat.id)) && !reconcileHistory(chat, sessions));
  if (!missing.length) return;
  deck.getAllSessions().then((all) => {
    if (currentIndex !== index) return;
    const sessions = sessionsById(all);
    for (const chat of missing) if (chats.get(chat.id) === chat) reconcileHistory(chat, sessions);
  }).catch((error) => deck.debugLog('history', `Could not refresh chats: ${error}`));
}

const accountDialog = $('account-dialog');
const accountForm = $('account-form');
const accountSteps = $('account-timeline');
const accountDetails = $('account-details');
const accountPrimary = $('account-primary');
const accountTimeout = 10 * 60 * 1000;
let accountAdd = null;
let accountOpener = null;
const accountPicker = modelPicker($('account-models-field'));

const accountActive = (run) => accountDialog.open && accountAdd === run && run.busy;
const accountBody = (index) => accountSteps.children[index].querySelector('.stp__body');

function accountStep(index, state, meta) {
  const set = (step, value) => {
    step.dataset.state = value;
    step.setAttribute('aria-label', t('common.label-value', {
      label: step.querySelector('.stp__t').textContent, value: t(`account.steps.state.${value}`),
    }));
  };
  const step = accountSteps.children[index];
  set(step, state);
  if (meta !== undefined) step.querySelector('.stp__m').textContent = meta;
  for (const other of [...accountSteps.children].slice(0, index)) {
    if (['running', 'waiting'].includes(other.dataset.state)) set(other, 'done');
  }
  if (index === 3 && state === 'done') {
    for (const other of accountSteps.children) other.querySelector('.stp__body').replaceChildren();
  }
}

function accountTimeline(kind) {
  const third = { claude: 'paste-code', codex: 'authorize', grok: 'enter-code',
    antigravity: 'authorize-google', opencode: 'paste-key' };
  const labels = ['account.steps.install', kind === 'opencode' ? 'account.sgn.choose-provider' : 'account.sgn.browser',
    `account.sgn.${third[kind] ?? 'authorize'}`, 'account.sgn.verify'];
  accountSteps.replaceChildren(...labels.map((label) => {
    const step = node('li', 'stp');
    step.innerHTML = `<span class="stp__dot"><svg class="icon i-ok" aria-hidden="true"><use href="#i-check"/></svg><svg class="icon i-bad" aria-hidden="true"><use href="#i-x"/></svg><svg class="icon i-skip" aria-hidden="true"><use href="#i-minus"/></svg></span><div><div class="stp__row"><span class="stp__t"></span><span class="stp__m"></span></div><div class="stp__body"></div></div>`;
    step.querySelector('.stp__t').textContent = t(label);
    return step;
  }));
  labels.forEach((_, i) => accountStep(i, 'pending'));
  if (kind === 'claude') accountStep(2, 'pending', t('account.sgn.code-optional'));
}

// OpenRouter signs in through the browser and Deck gets its key from there; every other API key is typed in, whichever provider it is for.
const accountOAuth = () => $('account-kind').value === 'openrouter';

function accountFields() {
  if (accountDialog.dataset.view !== 'form') return;
  const choice = $('account-kind').value;
  const oauth = accountOAuth();
  const kind = oauth ? 'api' : choice;
  const locked = Boolean(accountAdd?.busy || accountAdd?.registered);
  const api = kind === 'api';
  if (oauth) $('account-provider').value = 'openrouter';
  const change = Boolean(keyChange);
  const provider = keyChange?.provider ?? $('account-provider').value;
  const higgs = api && !oauth && provider === HIGGSFIELD;
  // A fixed provider asks only for the key (and model): its name and no spend limit are filled in.
  const fixed = oauth || (api && Object.hasOwn(KEY_PAGES, provider)) || higgs;
  const keyed = api && !oauth;
  for (const input of $('account-detail').querySelectorAll('input, select')) input.disabled = locked;
  $('account-models-field').hidden = kind !== 'opencode';
  accountPicker.setDisabled(locked || kind !== 'opencode');
  if (kind === 'opencode') accountPicker.start();
  $('account-paid-field').hidden = kind !== 'antigravity';
  $('account-agy-hint').hidden = kind !== 'antigravity';
  $('account-paid').disabled = locked || kind !== 'antigravity';
  apiPaidField();
  $('account-key-field').hidden = !keyed;
  $('account-provider-field').hidden = !keyed || change;
  $('account-spend-field').hidden = !keyed || fixed || change;
  $('account-name').closest('label').hidden = fixed || change;
  $('account-name').required = !fixed && !change;
  $('account-key-where').hidden = !keyed || !fixed || higgs;
  $('account-higgs-hint').hidden = !higgs;
  if (keyed && fixed && !higgs) {
    const link = $('account-key-where').querySelector('a');
    link.href = link.textContent = KEY_PAGES[provider];
  }
  for (const id of ['account-key', 'account-provider', 'account-spend', 'account-period']) $(id).disabled = locked || !keyed || (change && id !== 'account-key');
  $('account-provider').required = keyed && !change;
  $('account-key').required = keyed && !accountAdd?.registered;
  if (!keyed) $('account-key').value = '';
  if (!api || change) $('account-providers-state').hidden = true;
  else if (accountProviders) providersStatus();
  else loadProviders();
  if (oauth) fillModels();
  const hasModels = $('account-api-model').options.length > 0;
  const providersReady = Boolean(accountProviders?.list || accountProviders?.error);
  const showModelSelect = api && hasModels && !higgs && !change;
  const showModelText = api && !hasModels && providersReady && !higgs && !change;
  $('account-api-model-field').hidden = !showModelSelect;
  $('account-api-model').disabled = locked || !showModelSelect;
  $('account-api-model').required = showModelSelect;
  $('account-api-model-text-field').hidden = !showModelText;
  $('account-api-model-text').disabled = locked || !showModelText;
  $('account-api-model-text').required = showModelText;
  $('account-back').hidden = accountDialog.dataset.view !== 'form' || locked || change;
  $('account-submit').disabled = Boolean(accountAdd?.busy) || (api && !accountAdd?.registered && !showModelSelect && !showModelText && !higgs && !change);
}

// API providers load once per dialog open and stay in memory until it closes.
let accountProviders = null;

function providersStatus() {
  const { list, error } = accountProviders;
  const found = accountOAuth() ? list?.some((provider) => provider.id === 'openrouter') : list?.length;
  drawState($('account-providers-state'), error || (!list ? t('common.loading') : found ? '' : t('account.providers.empty')), Boolean(error));
}

async function loadProviders() {
  const state = accountProviders = { list: null, error: '' };
  providersStatus();
  try {
    const result = await deck.accountCli(['providers']);
    if (!Array.isArray(result?.providers)) throw new Error(t('account.error.update'));
    state.list = result.providers;
  } catch (error) {
    state.error = t('account.providers.error', { error: error?.message ?? String(error) });
  }
  if (accountProviders !== state) return;
  $('account-provider').replaceChildren(...(state.list ?? []).map((provider) => Object.assign(node('option', '', provider.name), { value: provider.id })),
    Object.assign(node('option', '', 'Higgsfield'), { value: HIGGSFIELD }));
  guessProvider();
  fillModels();
  accountFields();
}

$('account-providers-state').querySelector('button').onclick = loadProviders;

// A key's prefix picks its provider; the user can still change it.
const KEY_PREFIXES = [['sk-ant-', 'anthropic'], ['sk-or-', 'openrouter'], ['xai-', 'xai'], ['AIza', 'google'], ['gsk_', 'groq'], ['pplx-', 'perplexity'],
  ['hf_', 'huggingface'], ['csk-', 'cerebras'], ['fw_', 'fireworks-ai'], ['nvapi-', 'nvidia'], ['sk-', 'openai']];

function guessProvider() {
  if (accountOAuth() || keyChange || $('account-provider').value === HIGGSFIELD) return;
  const key = $('account-key').value.trim();
  const id = KEY_PREFIXES.find(([prefix]) => key.startsWith(prefix))?.[1];
  const select = $('account-provider');
  // DeepSeek keys also start with sk-, so that prefix never replaces a DeepSeek pick.
  if (!id || id === select.value || (id === 'openai' && select.value === 'deepseek') || ![...select.options].some((option) => option.value === id)) return;
  select.value = id;
  fillModels();
}

const modelLabel = (model) => (model.input == null || model.output == null ? model.name
  : t('account.model.price', { name: model.name, input: usd.format(model.input), output: usd.format(model.output) }));

function fillModels() {
  const provider = accountProviders?.list?.find((entry) => entry.id === $('account-provider').value);
  const models = provider?.models ?? [];
  const select = $('account-api-model');
  const fallback = (provider?.id === 'openrouter' ? models.find((model) => model.id.endsWith(':free')) : null) ?? models[0];
  // The user's pick survives a redraw of the same provider; otherwise the first model (or first :free for OpenRouter) is preselected.
  const keep = select.dataset.provider === provider?.id && models.some((model) => model.id === select.value) ? select.value : fallback?.id ?? '';
  select.replaceChildren(...models.map((model) => Object.assign(node('option', '', modelLabel(model)), { value: model.id })));
  select.value = keep;
  select.dataset.provider = provider?.id ?? '';
  apiPaidField();
}

// Google trains on free-tier API traffic, so its keys say whether billing is on.
function apiPaidField() {
  const google = $('account-kind').value === 'api' && $('account-provider').value === 'google';
  $('account-api-paid-field').hidden = !google;
  $('account-api-paid-hint').hidden = !google;
  $('account-api-paid').disabled = !google || Boolean(accountAdd?.busy || accountAdd?.registered);
}

$('account-key').oninput = () => {
  guessProvider();
  accountFields();
};
$('account-provider').addEventListener('change', () => {
  $('account-api-model-text').value = '';
  fillModels();
});
// Step one lists the account types; picking one shows its form in the same dialog, and Back returns to the list.
const accountTypes = $('account-types');
for (const [kind, name] of ACCOUNT_KINDS) {
  // DeepSeek keys are added through API key; its accounts still list as their own kind.
  if (kind === 'deepseek') continue;
  const option = node('button', 'acct-type');
  option.type = 'button';
  option.dataset.kind = kind;
  const tile = node('span', `ent__tile k-${kind}`);
  tile.append(kindIcon(kind));
  const text = node('span', 'ent__text');
  text.append(node('span', 'ent__name', name), node('span', 'ent__sub', t(`account.type.${kind}`)));
  const more = icon('chevron');
  more.classList.add('icon--sm');
  option.append(tile, text, more);
  option.onclick = () => pickAccountKind(kind);
  accountTypes.append(option);
}

function accountView(view) {
  const form = view === 'form';
  accountDialog.dataset.view = view;
  accountTypes.hidden = view !== 'type';
  $('account-sign-in').hidden = accountPrimary.hidden = $('account-mark').hidden = view !== 'sign-in';
  $('account-title').textContent = t('account.title');
  $('account-detail').hidden = !form;
  $('account-submit').hidden = !form;
  $('account-back').hidden = !form;
  $('account-sub').textContent = form ? kindName($('account-kind').value) : t('account.type.intro');
}

// A key or spend limit typed for one kind never goes to another, and the generic list starts from its own default.
function pickAccountKind(kind) {
  $('account-kind').value = kind;
  $('account-error').hidden = true;
  $('account-key').value = '';
  $('account-spend').value = '';
  $('account-api-model-text').value = '';
  $('account-provider').selectedIndex = 0;
  fillModels();
  accountView('form');
  accountFields();
  (kind === 'openrouter' ? $('account-back') : $('account-name')).focus();
}

$('account-back').onclick = () => {
  const kind = $('account-kind').value;
  $('account-error').hidden = true;
  accountView('type');
  accountTypes.querySelector(`[data-kind="${kind}"]`).focus();
};
$('account-key-where').querySelector('a').onclick = (event) => {
  event.preventDefault();
  openLink(event.currentTarget.href);
};

// Change key… opens the API key form for one account with its provider fixed and the key field empty; only the stored key is replaced.
let keyChange = null;
function changeKey(account, opener) {
  if (accountDialog.open) return;
  addAccount();
  accountOpener = opener;
  keyChange = { id: account.id, name: account.name, provider: account.kind === HIGGSFIELD ? HIGGSFIELD : account.provider ?? account.kind };
  pickAccountKind('api');
  $('account-title').textContent = t('account.key.change-title', { name: account.name });
  $('account-sub').textContent = kindName(account.kind === 'api' ? account.provider : account.kind);
  $('account-submit').textContent = t('account.key.save');
  $('account-key').focus();
}

async function saveKey() {
  const higgs = (keyChange?.provider ?? $('account-provider').value) === HIGGSFIELD;
  const key = $('account-key').value.trim();
  const problem = !key ? 'empty' : /\s/.test(key) ? 'spaces' : higgs && !/^[^:]+:.+$/.test(key) ? 'higgsfield' : '';
  const error = $('account-error');
  error.hidden = !problem;
  error.textContent = problem ? t(`account.key.error.${problem}`) : '';
  if (problem) return;
  const submit = $('account-submit');
  submit.disabled = true;
  submit.setAttribute('aria-busy', 'true');
  const name = keyChange?.name ?? 'Higgsfield';
  try {
    await (higgs ? deck.higgsfieldSetKey(key) : deck.accountSetKey(keyChange.id, key));
  } catch (failure) {
    error.textContent = t('account.key.error.save', { error: failure?.message ?? String(failure) });
    error.hidden = false;
    return;
  } finally {
    submit.disabled = false;
    submit.removeAttribute('aria-busy');
  }
  accountDialog.close();
  setAccounts(await deck.getAccounts());
  showUndo(t('account.key.saved', { name }), null, true);
}

function addAccount() {
  if (accountDialog.open) return;
  accountOpener = document.activeElement;
  $('usage').hidePopover();
  accountProviders = null;
  accountForm.reset();
  accountPicker.reset();
  $('account-provider').replaceChildren();
  $('account-api-model').replaceChildren();
  $('account-error').hidden = true;
  $('account-error').textContent = '';
  $('account-cancel').hidden = false;
  accountView('type');
  accountDialog.showModal();
  accountTypes.firstElementChild.focus();
}

function accountResult(result, json = false) {
  if (result.code !== 0) throw new Error(result.last || t('account.error.command-exit', { code: result.code }));
  if (!json) return result;
  try { return JSON.parse(result.last); }
  catch { throw new Error(t('account.error.update')); }
}

function accountSignInStatus(key, tone = '') {
  $('account-status').dataset.tone = tone;
  $('account-status-text').textContent = t(`account.sgn.${key}`);
}

function showAccountSignInTime(elapsed) {
  const seconds = Math.min(Math.floor(elapsed / 1000), accountTimeout / 1000);
  const time = $('account-clock');
  time.dateTime = `PT${seconds}S`;
  time.textContent = t('account.sgn.clock', { elapsed: `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}` });
}

function startAccountClock(run) {
  const start = Date.now();
  run.timer = setInterval(() => {
    const elapsed = Date.now() - start;
    showAccountSignInTime(elapsed);
    if (elapsed >= accountTimeout) failAccount(run, t('account.sgn.timeout-hint'), true);
  }, 1000);
}

function accountTerminalText(term) {
  const buffer = term.buffer.active;
  let text = '';
  for (let i = 0; i < buffer.length; i++) {
    const line = buffer.getLine(i);
    if (!line.isWrapped && i) text += '\n';
    text += line.translateToString(!buffer.getLine(i + 1)?.isWrapped);
  }
  return text.trimEnd();
}

async function copyAccountText(button, text, label) {
  try { await navigator.clipboard.writeText(text); }
  catch { showUndo(t('earlier.copy-failed'), null, true); return; }
  const caption = button.querySelector('span');
  const glyph = button.querySelector('use');
  button.classList.add('is-copied');
  if (caption) caption.textContent = t('info.card.copied');
  glyph.setAttribute('href', '#i-check');
  clearTimeout(button.copyTimer);
  button.copyTimer = setTimeout(() => {
    button.classList.remove('is-copied');
    if (caption) caption.textContent = label;
    glyph.setAttribute('href', '#i-copy');
  }, 1500);
}

function accountButton(key, glyph, classes = 'btn') {
  const button = node('button', classes);
  button.type = 'button';
  if (glyph) {
    const mark = icon(glyph);
    mark.classList.add('icon--sm');
    button.append(mark);
  }
  button.append(node('span', '', t(`account.sgn.${key}`)));
  return button;
}

function accountLink(run, step, hint) {
  const card = node('div', 'pull');
  card.innerHTML = '<div class="pull__url"><svg class="icon icon--sm" aria-hidden="true"><use href="#i-link"/></svg><code></code></div><div class="pull__acts"></div>';
  run.link = card.querySelector('code');
  const open = accountButton('open-link', 'external', 'btn btn--accent');
  const copy = accountButton('copy-link', 'copy');
  open.onclick = () => linkHandler.activate(null, run.link.textContent);
  copy.onclick = () => copyAccountText(copy, run.link.textContent, t('account.sgn.copy-link'));
  card.querySelector('.pull__acts').append(open, copy);
  card.append(node('p', 'stp__hint', t(`account.sgn.${hint}`)));
  accountBody(step).prepend(card);
}

function accountPrompt(run, password) {
  const row = node('div', 'mdl__add');
  const input = node('input', 'input input--mono');
  input.type = password ? 'password' : 'text';
  input.autocomplete = 'off';
  input.spellcheck = false;
  input.placeholder = t(password ? 'account.key.label' : 'account.sgn.paste-placeholder');
  input.setAttribute('aria-label', t(password ? 'account.key.label' : 'account.sgn.page-code'));
  const send = accountButton('send');
  send.disabled = true;
  input.oninput = () => { send.disabled = !input.value.trim(); };
  send.onclick = () => {
    if (!accountActive(run) || !run.pty || run.pty.exitCode != null || !input.value.trim()) return;
    deck.input(run.pty.id, `${input.value}\r`);
    input.value = '';
    input.disabled = send.disabled = true;
    accountStep(2, 'running');
    accountSignInStatus('reading');
  };
  input.onkeydown = (event) => {
    if (event.key === 'Enter' && !event.isComposing) {
      event.preventDefault();
      send.click();
    }
  };
  row.append(input, send);
  const body = accountBody(2);
  (password && run.link ? run.link.closest('.pull') : body).append(row);
  if (!password) body.append(node('p', 'stp__hint', t('account.sgn.paste-hint')));
  run.prompt = row;
}

function readAccountPrompt(run) {
  const text = accountTerminalText(run.term);
  const { kind } = run;
  let urlText = text;
  if (kind === 'antigravity') {
    if (!run.loginMethodSent && run.pty && /Select login method/i.test(text) && /^\s*>\s*1\.\s*Continue with Google/m.test(text)) {
      run.loginMethodSent = true;
      deck.input(run.pty.id, '\r');
    }
    urlText = text.replace(/(https:\/\/\S+)((?:\n \S+)+)/g, (_, url, rest) => url + rest.replaceAll('\n ', ''));
  }
  const current = text.slice(Math.max(text.lastIndexOf('◆'), text.lastIndexOf('◇'), 0));
  const dropMethodHint = () => { run.methodHintEl?.remove(); run.methodHintEl = null; };
  if (kind === 'opencode' && !run.methodHint && /^│\s+[●○]\s/m.test(current)) {
    run.methodHint = true;
    accountStep(2, 'waiting');
    run.methodHintEl = node('p', 'stp__hint', t('account.sgn.method-hint'));
    accountBody(2).append(run.methodHintEl);
    accountDetails.open = true;
  }
  if (!run.urlComplete) {
    const links = urlText.matchAll(/https:\/\/[^\s"'<>]+/gi);
    for (const match of links) {
      const url = match[0].replace(/[),.;!?]+$/, '');
      const host = URL.parse(url)?.hostname.replace(/\.$/, '');
      if (!host || /(?:^|\.)localhost$|^127\.|^\[::1\]$/i.test(host)) continue;
      if (!run.link) {
        if (kind === 'opencode') {
          dropMethodHint();
          const key = /\bAPI key\b/i.test(current);
          if (!key) accountSteps.children[2].querySelector('.stp__t').textContent = t('account.sgn.authorize');
          accountLink(run, 2, key ? 'key-hint' : 'browser-hint');
        }
        else {
          accountLink(run, 1, 'browser-hint');
          if (run.step === 1) {
            accountStep(1, 'waiting');
            accountSignInStatus('browser-waiting');
            if (kind === 'codex' || kind === 'antigravity') {
              run.step = 2;
              accountStep(2, 'waiting');
              accountBody(2).append(node('p', 'stp__hint', t(kind === 'codex' ? 'account.sgn.authorize-hint' : 'account.sgn.google-hint')));
            }
          }
        }
      }
      run.link.textContent = url;
      run.urlComplete = match.index + match[0].length < urlText.length;
      if (kind === 'opencode' && run.prompt) run.link.closest('.pull').append(run.prompt);
      break;
    }
  }
  const device = (kind === 'grok' || kind === 'codex' || kind === 'opencode') && [...text.matchAll(/\b[A-Z0-9]{4}-[A-Z0-9]{4,5}\b/g)]
    .find((match) => /\bcode\b/i.test(text.slice(Math.max(0, match.index - 64), match.index + match[0].length + 16)));
  if (!run.deviceCode && device) {
    run.deviceCode = node('b');
    dropMethodHint();
    run.step = 2;
    accountStep(2, 'waiting');
    accountSignInStatus('browser-waiting');
    const chip = node('div', 'code');
    const copy = accountButton('copy-code', 'copy', 'btn btn--xs');
    copy.onclick = () => copyAccountText(copy, run.deviceCode.textContent, t('account.sgn.copy-code'));
    chip.append(run.deviceCode, copy);
    accountBody(2).append(chip);
  }
  if (device && device[0].startsWith(run.deviceCode.textContent)) run.deviceCode.textContent = device[0];
  if (kind === 'opencode' && run.step === 1 && /(?:select|choose) (?:a )?provider/i.test(text)) {
    showAccountProviderMenu(run);
  }
  if (!run.prompt && ((kind === 'claude' && /Paste code here/i.test(text)) ||
      (kind === 'antigravity' && /paste the authorization code/i.test(text)) ||
      (kind === 'opencode' && /\b(?:enter|paste|provide|type)(?: your| an?| the)? API key\b|\bAPI key\s*[:>?]/i.test(current.replace(/^│\s+[●○].*$/gm, ''))))) {
    run.step = 2;
    dropMethodHint();
    accountStep(2, 'waiting');
    accountPrompt(run, kind === 'opencode');
    if (kind === 'claude' || kind === 'antigravity') accountSignInStatus('browser-waiting');
  }
}

function fitAccountTerminal() {
  const run = accountAdd;
  if (!run || !accountDialog.open || !accountDetails.open) return;
  if (!run.term.element) run.term.open($('account-terminal'));
  run.fit.fit();
  if (run.pty?.term === run.term) deck.resize(run.pty.id, run.term.cols, run.term.rows);
}

function stopAccountPty(run) {
  const pty = run.pty;
  if (!pty) return;
  run.pty = null;
  pty.input.dispose();
  if (pty.exitCode == null) deck.kill(pty.id);
  pty.finish();
  if (pty.term !== run.term) pty.term.dispose();
  if (run.prompt) {
    const input = run.prompt.querySelector('input');
    input.value = '';
    input.disabled = run.prompt.querySelector('button').disabled = true;
  }
}

async function startAccountPty(run, command, term = run.term) {
  const id = crypto.randomUUID();
  const pty = { id, term, exitCode: null, input: term.onData((data) => deck.input(id, data)) };
  pty.exited = new Promise((resolve) => { pty.finish = resolve; });
  run.pty = pty;
  const result = await deck.login({ ...command, id, cols: term.cols, rows: term.rows, name: run.name,
    accountId: run.kind === 'claude' && run.registered ? run.id : undefined });
  if (!accountActive(run)) {
    if (!result.error) deck.kill(id);
    return null;
  }
  if (result.error) throw new Error(result.error);
  return pty;
}

function showAccountProviderMenu(run) {
  if (run.menuHint) return;
  run.menuHint = true;
  accountStep(1, 'waiting');
  accountBody(1).replaceChildren(node('p', 'stp__hint', t('account.sgn.provider-hint')));
  accountDetails.open = true;
}

async function openCodeProvider(run, command) {
  const models = run.models.filter((model) => !freeModel(model));
  const provider = models[0]?.match(/^([\w.-]+)\//)?.[1];
  if (!provider || !models.every((model) => model.startsWith(`${provider}/`)) ||
      command.argv.join(' ') !== 'opencode auth login') return null;
  // Older OpenCode versions may only offer the interactive menu.
  const term = new Terminal({ cols: 120, rows: 20 });
  const pty = await startAccountPty(run, { ...command, argv: [...command.argv, '--help'] }, term);
  if (!pty) return null;
  const code = await pty.exited;
  if (!accountActive(run)) return null;
  const supported = code === 0 && /(?:^|\s)--provider\s/.test(accountTerminalText(term));
  stopAccountPty(run);
  if (!supported) return null;
  const selected = node('p', 'auto');
  const mark = icon('check');
  mark.classList.add('icon--sm');
  const [before, after] = t('account.sgn.provider-selected').split('{provider}');
  const text = node('span');
  text.append(before, node('kbd', '', provider), after);
  selected.append(mark, text);
  accountBody(1).append(selected);
  return { ...command, argv: [...command.argv, '--provider', provider] };
}

function failAccount(run, error, timedOut = false) {
  if (!accountActive(run)) return;
  run.busy = false;
  clearInterval(run.timer);
  stopAccountPty(run);
  if (timedOut && run.oauth) deck.accountOpenrouterCancel();
  accountStep(run.step, 'failed');
  accountBody(run.step).append(node('p', 'stp__warn', error));
  accountSignInStatus(timedOut ? 'timed-out' : 'failed', 'bad');
  accountDetails.open = true;
  accountPrimary.textContent = t('common.retry');
  accountPrimary.disabled = false;
}

function clearAccountAdd() {
  const run = accountAdd;
  accountAdd = null;
  if (run) {
    clearInterval(run.timer);
    if (run.oauth && run.busy) deck.accountOpenrouterCancel();
    stopAccountPty(run);
    run.term.dispose();
  }
  $('account-key').value = '';
}

accountForm.onchange = accountFields;
accountDialog.oncancel = (event) => {
  event.preventDefault();
  clearAccountAdd();
  accountDialog.close();
};
accountDialog.onclose = () => {
  if (accountDialog.open) return;
  clearAccountAdd();
  accountProviders = null;
  keyChange = null;
  $('account-submit').textContent = t('common.add');
  if (accountOpener?.checkVisibility()) accountOpener.focus();
  else if (settingsDialog.open) $('account-add').focus();
  else if ($('usage-open').checkVisibility()) $('usage-open').focus();
  accountOpener = null;
};
$('account-cancel').onclick = () => accountDialog.dispatchEvent(new Event('cancel', { cancelable: true }));
$('account-add').onclick = addAccount;
$('account-add-other').onclick = addAccount;
// Add key… opens the same dialog on its API key form.
$('key-add').onclick = () => {
  addAccount();
  if (accountDialog.open) pickAccountKind('api');
};
accountDetails.ontoggle = fitAccountTerminal;
$('account-copy-output').onclick = (event) => {
  event.preventDefault();
  if (accountAdd) copyAccountText(event.currentTarget, accountTerminalText(accountAdd.term));
};
accountPrimary.onclick = () => {
  const run = accountAdd;
  if (!run || run.busy) return;
  if (run.done) {
    clearAccountAdd();
    accountDialog.close();
  } else if (run.kind === 'api' && !run.oauth && !run.registered) {
    clearAccountAdd();
    accountView('form');
    accountFields();
    $('account-key').focus();
  } else {
    stopAccountPty(run);
    run.term.dispose();
    const { kind, id, name, models, oauth, registered, modelsPending, args, model, displayKind } = run;
    runAccountAdd({ kind, id, name, models, oauth, registered, modelsPending, args, model, displayKind });
  }
};

deck.onAccountCliLine((line) => {
  if (accountAdd?.busy && accountAdd.registering) accountAdd.term.writeln(line);
});
deck.onAccountLoginFinished(({ id, error }) => {
  if (accountAdd?.pty?.id === id) accountAdd.loginError = error;
});
deck.onData((id, data) => {
  const run = accountAdd;
  const pty = run?.pty;
  if (pty?.id !== id || !accountActive(run)) return;
  pty.term.write(data, () => {
    if (run.pty === pty && pty.term === run.term && accountActive(run)) readAccountPrompt(run);
  });
});
deck.onExit((id, code) => {
  const pty = accountAdd?.pty;
  if (pty?.id !== id) return;
  pty.exitCode = code;
  // Drain xterm's write queue before reading the last prompt or the help output.
  pty.term.write('', () => pty.finish(code));
});

accountForm.onsubmit = (event) => {
  event.preventDefault();
  if (accountDialog.dataset.view !== 'form') return;
  if (keyChange || ($('account-kind').value === 'api' && $('account-provider').value === HIGGSFIELD)) return saveKey();
  const oauth = accountOAuth();
  const kind = oauth ? 'api' : $('account-kind').value;
  const provider = oauth ? 'openrouter' : $('account-provider').value;
  const fixed = oauth || (kind === 'api' && Object.hasOwn(KEY_PAGES, provider));
  const taken = (value) => [...accountState.accounts, ...accountState.others].some((a) => a.id === value);
  let name = $('account-name').value.trim();
  if (fixed) {
    name = provider;
    for (let n = 2; taken(name); n++) name = `${provider}-${n}`;
  }
  const id = name.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 32);
  const models = accountPicker.selected();
  const error = !id ? t('account.error.name') : taken(id) ? t('account.error.exists', { id })
    : kind === 'opencode' && !models.length ? t('account.models.required') : '';
  $('account-error').textContent = error;
  $('account-error').hidden = !error;
  if (error) return;

  const args = ['add', kind, id];
  const model = ($('account-api-model-field').hidden ? $('account-api-model-text').value : $('account-api-model').value).trim();
  if (kind === 'opencode') args.push(models[0]);
  if (kind === 'antigravity' && $('account-paid').checked) args.push('--paid');
  if (kind === 'api') {
    const amount = $('account-spend').value.trim();
    args.push(provider, model, ...(amount ? ['--limit', amount, $('account-period').value] : []));
    if (provider === 'google' && $('account-api-paid').checked) args.push('--paid');
  }
  const key = $('account-key').value.trim();
  $('account-key').value = '';
  runAccountAdd({ kind, id, name, models, oauth, args, model, displayKind: fixed ? provider : kind }, key);
};

async function runAccountAdd(run, key) {
  const { kind, id, name, oauth } = run;
  accountAdd = run;
  run.busy = true;
  run.step = 0;
  const options = termOptions();
  options.theme.foreground = token('--color-ink-2');
  run.term = new Terminal({ ...options, cols: 120, rows: 20, fontFamily: token('--font-outlier'),
    fontSize: parseFloat(getComputedStyle(document.documentElement).fontSize) * 0.6875, lineHeight: 1.6 });
  run.fit = new FitAddon();
  run.term.loadAddon(run.fit);
  run.term.attachCustomKeyEventHandler((event) => {
    if (event.key !== 'Escape') return true;
    if (event.type === 'keydown') {
      event.preventDefault();
      accountDialog.dispatchEvent(new Event('cancel', { cancelable: true }));
    }
    return false;
  });
  accountView('sign-in');
  $('account-title').textContent = t('account.sign-in.folder', { name: kindName(run.displayKind ?? kind) });
  $('account-sub').textContent = name;
  const mark = $('account-mark');
  mark.className = `sgn__mark k-${run.displayKind ?? kind}`;
  mark.replaceChildren(kindIcon(run.displayKind ?? kind));
  accountDetails.open = false;
  $('account-command').textContent = '';
  $('account-terminal').replaceChildren();
  $('account-cancel').hidden = false;
  accountPrimary.textContent = t('account.sgn.done');
  accountPrimary.disabled = true;
  accountTimeline(kind);
  accountSignInStatus('reading');
  showAccountSignInTime(0);
  accountDialog.querySelector('.mdl__close').focus();
  try {
    if (!run.registered) {
      run.registering = true;
      accountStep(0, oauth || kind === 'api' ? 'skipped' : 'running');
      if (oauth) {
        run.step = 2;
        accountStep(1, 'done');
        accountStep(2, 'waiting');
        accountBody(2).append(node('p', 'stp__hint', t('account.openrouter.waiting')));
        accountSignInStatus('browser-waiting');
        startAccountClock(run);
      }
      if (kind === 'claude') {
        const result = await deck.installCli(kind);
        if (!accountActive(run)) return;
        accountResult(result);
        accountStep(0, 'done');
      } else {
        let pending;
        try {
          pending = oauth ? deck.accountOpenrouterSignIn(id, run.model)
            : deck.accountCli(run.args, kind === 'api' ? `${key}\n` : null);
        } finally { key = undefined; }
        const result = await pending;
        if (!accountActive(run)) return;
        const added = accountResult(result, true);
        if (added.ok !== true || added.id !== id || added.kind !== kind || typeof added.loggedIn !== 'boolean') {
          throw new Error(t('account.error.add'));
        }
        run.registered = true;
        run.loggedIn = added.loggedIn;
        run.modelsPending = kind === 'opencode';
        if (!oauth && kind !== 'api') accountStep(0, 'done');
      }
    } else accountStep(0, kind === 'api' ? 'skipped' : 'done');
    run.registering = false;
    if (run.modelsPending) {
      await deck.setAccountModels(id, run.models);
      if (!accountActive(run)) return;
      run.modelsPending = false;
    }

    let status;
    run.step = 1;
    if (oauth) accountStep(1, 'done');
    else if (kind === 'api') {
      accountStep(1, 'skipped');
      accountStep(2, 'skipped');
    } else if (run.loggedIn) {
      accountStep(1, 'skipped');
      accountStep(2, 'skipped');
    } else {
      accountStep(1, 'running');
      startAccountClock(run);
      let command = null;
      if (kind !== 'claude') {
        const result = await deck.accountCli(['login-command', id]);
        if (!accountActive(run)) return;
        command = accountResult(result, true);
      }
      if (command?.argv === null) {
        accountStep(1, 'skipped');
        accountStep(2, 'skipped');
      } else {
        if (kind !== 'claude' && (!Array.isArray(command?.argv) || !command.argv.length ||
            !command.env || typeof command.env !== 'object')) throw new Error(t('account.error.update'));
        if (kind === 'opencode') {
          const withProvider = await openCodeProvider(run, command);
          if (!accountActive(run)) return;
          if (withProvider) command = withProvider;
          else showAccountProviderMenu(run);
        }
        $('account-command').textContent = command?.argv.join(' ') ?? 'claude auth login';
        const pty = await startAccountPty(run, command);
        if (!accountActive(run)) return;
        if (kind === 'claude') {
          const code = await pty.exited;
          if (!accountActive(run)) return;
          if (code !== 0 || run.loginError) throw new Error(run.loginError || t('account.error.sign-in'));
          run.registered = true;
        } else {
          while (accountActive(run)) {
            const result = await deck.accountCli(['status', id]);
            if (!accountActive(run)) return;
            status = accountResult(result, true);
            if (status.id !== id || status.kind !== kind || typeof status.installed !== 'boolean' || typeof status.loggedIn !== 'boolean') {
              throw new Error(t('account.error.update'));
            }
            if (status.loggedIn) break;
            if (pty.exitCode != null && pty.exitCode !== 0) throw new Error(t('account.error.sign-in'));
            await new Promise((resolve) => setTimeout(resolve, 2000));
          }
        }
        if (!accountActive(run)) return;
        stopAccountPty(run);
        accountStep(1, 'done');
        if (['claude', 'grok'].includes(kind) && accountSteps.children[2].dataset.state === 'pending') accountStep(2, 'skipped');
        else accountStep(2, 'done');
      }
    }
    run.step = 3;
    accountStep(3, 'running');
    accountSignInStatus('reading');
    const state = await deck.getAccounts();
    if (!accountActive(run)) return;
    const account = (kind === 'claude' ? state.accounts : state.others).find((other) => other.id === id);
    if (!account || (kind === 'claude' && !account.signedIn)) throw new Error(t('account.error.sign-in'));
    setAccounts(state);
    loadTraining();
    clearInterval(run.timer);
    run.busy = false;
    run.done = true;
    accountStep(3, 'done', [account.email || status?.email, account.plan || status?.plan].filter(Boolean).join(' · '));
    accountSignInStatus('signed-in', 'ok');
    $('account-cancel').hidden = true;
    accountPrimary.disabled = false;
  } catch (error) {
    failAccount(run, error.message || String(error));
  }
}

function signInAccount(account, opener) {
  if (accountDialog.open) return;
  accountOpener = opener?.closest('#usage') ? $('usage-open') : opener;
  $('usage').hidePopover();
  accountDialog.showModal();
  runAccountAdd({ kind: account.kind ?? 'claude', id: account.id, name: account.name,
    models: account.models?.length ? account.models : [account.model ?? ''], registered: true });
}

// xterm reports a selection only on mouseup, so output during a drag would see it as stale and clear it.
let mouseHeld = false;
addEventListener('mousedown', () => (mouseHeld = true), true);
addEventListener('mouseup', () => (mouseHeld = false), true);
// WebView2 shows the browser's own menu (Back, Refresh, Print) wherever the Deck has none; Electron showed nothing. Text fields keep it for cut, copy and paste.
addEventListener('contextmenu', (event) => event.target.closest('input, textarea:not(.xterm-helper-textarea), [contenteditable="true"]') || event.preventDefault());

// A chat's look; the MCP sign-in window shares it.
const termOptions = () => ({
  linkHandler,
  fontFamily: token('--font-term'),
  fontSize: 14,
  theme: {
    background: token('--color-paper-3'),
    foreground: token('--color-ink'),
    cursor: token('--color-ink'),
    selectionBackground: token('--color-accent-soft'),
  },
});

// chain: the sessions this chat went through before, oldest first. It shows them above its terminal, in a scrolling shell the terminal keeps its full height in.
// linkFrom: a handoff's parent, saved once the new session is indexed.
// detach: a handoff that leaves the chain's own rules behind, recorded as a rules root once indexed so its rules chain starts fresh; its parent link stays.
// tab: the tab element a handoff reuses, so no second tab appears.
async function openChat({ id, cwd, name, resume, group, space, handoff, chain, linkFrom, detach, showHistory = true, tab }) {
  const el = document.createElement('div');
  el.className = 'term';
  const shell = showHistory && chain?.length ? node('div', 'chat-scroll') : null;
  shell?.append(el);
  $('term-area').append(shell ?? el);
  const options = termOptions();
  options.theme.background = token('--color-paper'); // The stage's own surface.
  const term = new Terminal({ scrollback: 10000, ...options });
  const fit = new FitAddon();
  term.loadAddon(fit);
  term.open(el);

  const chat = { id, cwd, name, el, root: shell ?? el, shell, chain: chain?.length ? chain : null, linkFrom, detach, showHistory, handoffPrompt: handoff?.prompt, term, fit, state: 'starting', trustUntil: null, status: null, busy: false, inputAt: 0, pendingSpace: space, group, tab, pinned: tab?.classList.contains('is-pinned') };
  chats.set(id, chat);
  if (tab) {
    tab.chat = chat;
    tab.querySelector('.tab__open').firstElementChild.replaceWith(statusIcon(null));
  }
  if (shell) showEarlier(chat);
  activate(id);
  chat.cols = term.cols;
  chat.rows = term.rows;
  term.onData((data) => {
    chat.inputAt = Date.now();
    if (data === '\x07') holdOutput(chat); // Ctrl+G: Claude Code clears the screen before it opens $VISUAL.
    deck.input(id, data);
  });
  // xterm keeps a selection over cells that Claude Code redraws; it goes once the text under it changes.
  term.onSelectionChange(() => (chat.selected = term.getSelection()));
  term.onWriteParsed(() => {
    if (!mouseHeld && term.hasSelection() && term.getSelection() !== chat.selected) term.clearSelection();
  });
  term.onTitleChange((title) => onTitle(chat, title));
  term.attachCustomKeyEventHandler((event) => handleTerminalKey(chat, event));
  term.registerLinkProvider(linkProvider(chat));
  makeDock(chat);

  const size = { id, cols: term.cols, rows: term.rows };
  chat.bypassOn = chatBypass(chat, handoff);
  chat.adminOn = await confirmAdmin(chat.bypassOn, chatAdmin(chat, handoff));
  const result = await (handoff ? deck.continueIn({ ...size, ...handoff, bypass: chat.bypassOn, admin: chat.adminOn })
    : deck.start({ ...size, cwd, resume, group, space: chat.pendingSpace, bypass: chat.bypassOn, admin: chat.adminOn, frugal: !resume && startsWithFrugal() }));
  if (result.error) {
    chat.state = 'error';
    chat.error = result.error;
  }
  chat.account = result.account;
  chat.claudeVersion = result.claudeVersion;
  // A handoff block opens with /frugal, so that chat already runs in Frugal mode.
  chat.frugal = Boolean(handoff) || result.frugal === true;
  render();
  const pending = resume && !result.error && pendingHandoffs()[id];
  if (pending) {
    deck.debugLog('handoff', `${id}: pending handoff offered again`);
    offerHandoff(id, pending);
  }
  return result;
}

// From this context size on, every turn re-sends enough that a fresh session is worth starting unasked.
const HANDOFF_AUTO_TOKENS = 150000;
const handoffAuto = () => localStorage.getItem('handoffAuto') !== 'false';
const handoffDelay = () => {
  const seconds = Number(localStorage.getItem('handoffDelay') ?? 10);
  return Number.isInteger(seconds) && seconds >= 0 && seconds <= 600 ? seconds : 10;
};
const handoffNotes = () => localStorage.getItem('handoffNote') !== 'false';
// Where a handoff's new chat goes: the old chat's tab with its earlier sessions above it, the old tab's place, or a tab of its own.
const HANDOFF_MODES = ['same', 'replace', 'new'];
const handoffMode = () => HANDOFF_MODES.find((mode) => mode === localStorage.getItem('handoffMode')) ?? 'same';
// A handoff not yet answered outlives a Deck restart: its chat offers it again when it resumes.
const pendingHandoffs = () => {
  try { return JSON.parse(localStorage.getItem('pendingHandoffs') || '{}'); } catch { return {}; }
};
function savePendingHandoff(id, handoff) {
  const all = pendingHandoffs();
  if (handoff) all[id] = handoff;
  else delete all[id];
  localStorage.setItem('pendingHandoffs', JSON.stringify(all)); // frugal: a chat closed for good keeps its entry; prune by age if the list grows
}

function stopCountdown(chat) {
  if (!chat.handoff?.timer) return;
  clearInterval(chat.handoff.timer);
  chat.handoff.timer = null;
}

// Counts down only while its chat is on screen, so it never opens a tab over another chat.
function startCountdown(chat) {
  chat.handoff.paused = false;
  chat.handoff.timer = setInterval(() => {
    if (activeId !== chat.id) {
      if (!chat.handoff.waiting) deck.debugLog('handoff', `${chat.id}: countdown waits, its chat is not on screen`);
      chat.handoff.waiting = true;
      return;
    }
    chat.handoff.waiting = false;
    chat.handoff.left -= 1;
    if (chat.handoff.left > 0) drawHandoff();
    else continueHandoff(chat);
  }, 1000);
}

// Typing in the handoff pauses its countdown; Save and wait resumes it.
function pauseCountdown() {
  const chat = chats.get(activeId);
  if (!chat?.handoff?.timer) return;
  stopCountdown(chat);
  chat.handoff.paused = true;
  drawHandoff();
}

function drawHandoff() {
  const handoff = chats.get(activeId)?.handoff;
  $('handoff').hidden = !handoff;
  if (!handoff) return;
  const text = $('handoff-text');
  if (document.activeElement !== text) text.value = handoff.prompt;
  const note = $('handoff-note');
  note.parentElement.hidden = !handoffNotes();
  if (document.activeElement !== note) note.value = handoff.note;
  drawHandoffFiles(handoffNotes() ? handoff.files : []);
  const size = tp('handoff.context', handoff.tokens, { count: compact.format(handoff.tokens) });
  const counting = handoff.timer || handoff.paused;
  $('handoff-status').textContent = handoff.timer ? tp('handoff.countdown', Math.max(handoff.left, 0), { size }) : handoff.paused ? t('handoff.paused', { size }) : size;
  const stop = $('handoff-stop');
  stop.textContent = counting ? t('common.cancel') : t('undo.dismiss.label');
  stop.dataset.tip = counting ? t('handoff.stop.tip') : t('handoff.dismiss.tip');
  $('handoff-save').hidden = !handoff.paused;
  drawHandoffRules(handoff);
  $('handoff').classList.toggle('is-paused', Boolean(handoff.paused));
  const bar = $('handoff-bar');
  bar.hidden = !counting;
  // The bar runs one second ahead of the text, so it empties as the count ends; paused, it holds.
  if (counting) bar.style.setProperty('--handoff-left', Math.max(handoff.left - 1, 0) / (handoff.total || 1));
}

// The chat's own rules, when it has any, can go with the new chat or stay behind; the box asks, on by default.
async function loadHandoffRules(chat, handoff) {
  try {
    const place = chatPlace(chat);
    const data = await deck.chatRules({ id: rulesSession(chat), folder: chat.cwd, group: place.group, space: place.space });
    if (chat.handoff !== handoff || !hasRules(data.diff)) return;
    handoff.rules = { carry: true, diff: data.diff, source: rulesSource(place) };
    drawHandoff();
  } catch (error) {
    deck.debugLog('handoff', `${chat.id}: rules not read: ${error}`);
  }
}

const ruleLabel = (id) => (id.includes('@') ? id.split('@')[0] : mcpLabel(id));
function drawHandoffRules({ rules }) {
  $('handoff-rules-row').hidden = !rules;
  if (!rules) return;
  const { diff, source, carry } = rules;
  const summary = [...diff.mcpOn, ...diff.pluginsOn].map((id) => t('rules.summary.added', { name: ruleLabel(id) }))
    .concat([...diff.mcpOff, ...diff.pluginsOff].map((id) => t('rules.summary.off', { name: ruleLabel(id) })));
  $('handoff-rules').checked = carry;
  $('handoff-rules-hint').textContent = carry ? summary.join(', ') : t(`handoff.rules.off.${source.type}`, { name: source.name });
}

function drawHandoffFiles(files) {
  const list = $('handoff-files');
  list.hidden = !files.length;
  const key = JSON.stringify(files);
  if (list.dataset.files === key) return; // The countdown redraws every second; the chips stay as they are.
  list.dataset.files = key;
  const thumbs = new Map();
  list.replaceChildren(...files.map((file) => attachItem(file, thumbs, () => {
    const handoff = chats.get(activeId)?.handoff;
    if (!handoff) return;
    pauseCountdown();
    handoff.files = handoff.files.filter((other) => other !== file);
    drawHandoff();
    $('handoff-note').focus();
  })));
}

// The handoff is the one the files were meant for: a file dialog or a paste can end after another replaced it.
function addHandoffFiles(handoff, paths) {
  if (!handoff || !paths.length) return;
  handoff.files = [...new Set([...handoff.files, ...paths])];
  drawHandoff();
}

async function continueHandoff(chat) {
  stopCountdown(chat);
  if (chat.handoff.starting) return;
  chat.handoff.starting = true;
  const { note, instant } = chat.handoff;
  // The new chat gets its prompt as an argument, not a paste, so files go as the prompt editor's @"path" mentions.
  const extra = [note.trim(), ...chat.handoff.files.map(mentionOf)].filter(Boolean).join(' ');
  const prompt = extra ? t('handoff.prompt-note', { prompt: chat.handoff.prompt.trimEnd(), note: extra }) : chat.handoff.prompt;
  const mode = handoffMode();
  const id = crypto.randomUUID();
  const leave = chat.handoff.rules?.carry === false;
  const chain = [...(chat.chain ?? []), chat.id];
  // Except in mode new, the new chat runs in this chat's tab element: no second tab is added.
  const tab = mode === 'new' ? undefined : chat.tab;
  const result = await openChat({ id, cwd: chat.cwd, name: t('bar.new.label'), handoff: { from: chat.id, accountId: chat.account, prompt, rules: !leave }, chain, linkFrom: chat.id, detach: leave, showHistory: mode === 'same', tab });
  deck.debugLog('handoff', `${chat.id}: new session ${result.error ? `failed: ${result.error}` : 'started'}, mode ${mode}`);
  // A failed start keeps the prompt, so nothing typed into it is lost.
  if (!result.error) {
    chat.handoff = null;
    savePendingHandoff(chat.id, null);
    if (tab) await closeChat(chat.id, true); // The handoff came from this chat: no close confirmation.
    const next = chats.get(id);
    if (next) refreshHistories(currentIndex, [next]);
  }
  else {
    if (chat.handoff) chat.handoff.starting = false;
    if (tab) {
      tab.chat = chat;
      tab.querySelector('.tab__open').firstElementChild.replaceWith(statusIcon(chat.status));
      chat.error = result.error;
      setTimeout(() => {
        if (chat.error !== result.error) return;
        chat.error = null;
        render();
      }, 5000);
      await closeChat(id, true);
      activate(chat.id);
    }
  }
  render();
  if (!result.error && instant && localStorage.getItem('handoffInstantShown') !== 'true') {
    localStorage.setItem('handoffInstantShown', 'true');
    if (await askConfirm(t('handoff.instant.title'), t('handoff.instant.text'), t('handoff.instant.settings'))) openSettings('handoff');
  }
}

deck.onHandoff(offerHandoff);
function offerHandoff(id, { prompt, tokens }) {
  const chat = chats.get(id);
  if (!chat) {
    deck.debugLog('handoff', `${id}: no tab for this chat, handoff dropped`);
    return;
  }
  savePendingHandoff(id, { prompt, tokens });
  if (chat.handoff) stopCountdown(chat);
  const delay = handoffDelay();
  const auto = handoffAuto() && tokens >= HANDOFF_AUTO_TOKENS;
  deck.debugLog('handoff', `${id}: ${tokens} tokens, auto ${auto} (setting ${handoffAuto()}, from ${HANDOFF_AUTO_TOKENS}), delay ${delay} s, on screen ${activeId === id}`);
  chat.handoff = { prompt, note: '', files: [], tokens, left: delay, total: delay, timer: null, paused: false, instant: auto && delay === 0, rules: null };
  loadHandoffRules(chat, chat.handoff);
  if (auto && delay === 0 && activeId === id) {
    continueHandoff(chat);
    return;
  }
  if (auto) startCountdown(chat);
  drawHandoff();
}

$('handoff-text').addEventListener('focus', pauseCountdown);
$('handoff-rules').addEventListener('focus', pauseCountdown);
$('handoff-rules').onchange = (event) => {
  const handoff = chats.get(activeId)?.handoff;
  if (!handoff?.rules) return;
  handoff.rules.carry = event.target.checked;
  drawHandoff();
};
$('handoff-note').addEventListener('focus', pauseCountdown);
$('handoff-text').addEventListener('input', (event) => {
  const chat = chats.get(activeId);
  if (chat?.handoff) chat.handoff.prompt = event.target.value;
});
$('handoff-note').addEventListener('input', (event) => {
  const chat = chats.get(activeId);
  if (chat?.handoff) chat.handoff.note = event.target.value;
});
$('handoff-attach').onclick = () => {
  const handoff = chats.get(activeId)?.handoff;
  if (!handoff) return;
  pauseCountdown(); // Before the file dialog, so the count cannot end behind it.
  deck.pickFiles().then((files) => addHandoffFiles(handoff, files));
};
$('handoff-note').addEventListener('paste', async (event) => {
  const handoff = chats.get(activeId)?.handoff;
  const paths = pastedPaths(event);
  if (!paths) return;
  pauseCountdown();
  addHandoffFiles(handoff, await paths);
});
acceptDrop($('handoff'), (paths) => {
  pauseCountdown();
  addHandoffFiles(chats.get(activeId)?.handoff, paths);
}, () => handoffNotes() && Boolean(chats.get(activeId)?.handoff));
$('handoff-stop').onclick = () => {
  const chat = chats.get(activeId);
  if (!chat?.handoff) return;
  if (chat.handoff.timer || chat.handoff.paused) {
    stopCountdown(chat);
    chat.handoff.paused = false;
  } else {
    chat.handoff = null;
    savePendingHandoff(chat.id, null);
  }
  drawHandoff();
};
$('handoff-save').onclick = () => {
  const chat = chats.get(activeId);
  if (!chat?.handoff?.paused) return;
  startCountdown(chat);
  drawHandoff();
};
$('handoff-continue').onclick = () => {
  const chat = chats.get(activeId);
  if (chat?.handoff?.prompt.trim()) continueHandoff(chat);
};

// The prompt comes before anything else, so a resumed transcript later on is never read as one.
const TRUST_PROMPT_MS = 15000;
const alwaysTrusts = () => localStorage.getItem('alwaysTrust') === 'true';

const TRUST_RETRY_MS = 1000;

function answerTrustPrompt(chat) {
  if (!chats.has(chat.id) || !alwaysTrusts()) return;
  // Counted from the first output, so a slow start (UAC, a busy machine) still gets its answer.
  chat.trustUntil ??= Date.now() + TRUST_PROMPT_MS;
  if (Date.now() > chat.trustUntil) return;
  const key = terminalTrustPromptKey(chat.term);
  // A key sent before the TUI reads input is lost, so the same answer goes again while the screen still asks.
  if (!key || (chat.trustSent === key && Date.now() - chat.trustSentAt < TRUST_RETRY_MS)) return;
  chat.trustSent = key;
  chat.trustSentAt = Date.now();
  deck.input(chat.id, key);
  clearTimeout(chat.trustTimer);
  chat.trustTimer = setTimeout(() => answerTrustPrompt(chat), TRUST_RETRY_MS);
}

// A shortcut is a combo like "Ctrl+Shift+K". The Settings > Shortcuts rows record it; the handlers below compare against it.
const SHORTCUTS = { palette: 'Ctrl+Shift+K', send: 'Ctrl+Enter', rec: 'Ctrl+Shift+R', snap: 'Alt+Shift+S' };
const SHORTCUT_TITLES = { rec: 'settings.recorder.title', snap: 'settings.snap.title' };
const shortcutName = (action) => t(SHORTCUT_TITLES[action] ?? `settings.shortcuts.${action}.label`);
function savedShortcuts() {
  try { return JSON.parse(localStorage.getItem('shortcuts')) ?? {}; } catch { return {}; }
}
const shortcutOf = (action) => (typeof savedShortcuts()[action] === 'string' ? savedShortcuts()[action] : SHORTCUTS[action]);
// null while only a modifier is down.
function comboOf(event) {
  if (['Control', 'Shift', 'Alt', 'Meta', 'AltGraph'].includes(event.key)) return null;
  const key = event.key === ' ' ? 'Space' : event.key === '+' ? 'Plus' : event.key.length === 1 ? event.key.toUpperCase() : event.key;
  return [event.ctrlKey && 'Ctrl', event.metaKey && 'Meta', event.altKey && 'Alt', event.shiftKey && 'Shift', key].filter(Boolean).join('+');
}
const matchesShortcut = (event, action) => comboOf(event) === shortcutOf(action);

const settingsSearch = $('settings-search');
const searchedLoaded = new Set();
const shortcutRow = (action) => settingsDialog.querySelector(`[data-row="${action}"]`);
let recordingShortcut = null;
function showShortcut(action, combo = shortcutOf(action)) {
  const button = shortcutRow(action).querySelector('[data-edit]');
  for (const keys of settingsDialog.querySelectorAll(`kbd[data-sc="${action}"]`)) {
    keys.replaceChildren(...combo.split('+').map((part) => node('b', '', part === 'Plus' ? '+' : part)));
  }
  button.setAttribute('aria-label', t('settings.shortcuts.change', { name: shortcutName(action) }));
}
function drawShortcut(action) {
  showShortcut(action);
  const reset = shortcutRow(action).querySelector('[data-reset]');
  const label = t('settings.shortcuts.reset', { name: shortcutName(action) });
  reset.hidden = shortcutOf(action) === SHORTCUTS[action];
  reset.dataset.tip = label;
  reset.setAttribute('aria-label', label);
}
function shortcutWarning(action, text) {
  const warning = shortcutRow(action).querySelector('[data-warn]');
  warning.hidden = !text;
  warning.querySelector('span').textContent = text ?? '';
}
function stopRecording() {
  if (!recordingShortcut) return;
  const { action, button } = recordingShortcut;
  recordingShortcut = null;
  button.setAttribute('aria-pressed', 'false');
  shortcutWarning(action);
  showShortcut(action);
}
function setShortcut(action, combo) {
  const saved = savedShortcuts();
  if (combo === SHORTCUTS[action]) delete saved[action]; else saved[action] = combo;
  localStorage.setItem('shortcuts', JSON.stringify(saved));
  stopRecording();
  shortcutWarning(action);
  drawShortcut(action);
  if (action === 'snap') drawSnap();
}
// Deck Snap's is a global hotkey: Windows must take the keys before they are saved, else the old ones stay.
async function setSnapShortcut(combo) {
  const on = snapOn();
  const result = await callSnap('snap_hotkey', { on, combo });
  if (result.error) return shortcutWarning('snap', t('snap.hotkey.failed', { error: result.error }));
  if (result.failed.length) {
    const previous = shortcutOf('snap');
    await callSnap('snap_hotkey', { on, combo: previous });
    return shortcutWarning('snap', t('snap.hotkey.taken', { keys: result.failed.join(', ') }));
  }
  setShortcut('snap', combo);
}
for (const action of Object.keys(SHORTCUTS)) {
  const row = shortcutRow(action);
  const button = row.querySelector('[data-edit]');
  button.onclick = () => {
    const again = recordingShortcut?.button === button;
    stopRecording();
    if (again) return;
    recordingShortcut = { action, button };
    button.setAttribute('aria-pressed', 'true');
    button.querySelector('kbd').textContent = t('settings.shortcuts.press');
  };
  button.onblur = stopRecording;
  row.querySelector('[data-reset]').onclick = () => {
    setShortcut(action, SHORTCUTS[action]);
    button.focus();
  };
  drawShortcut(action);
}
for (const [action, id] of [['rec', 'settings-recorder-keys'], ['snap', 'settings-snap-keys']]) {
  $(id).setAttribute('aria-label', t('settings.shortcuts.change', { name: shortcutName(action) }));
  $(id).onclick = () => {
    clearSettingsSearch();
    showSettingsSection('shortcuts', 'tools');
    shortcutRow(action).querySelector('[data-edit]').focus();
  };
}
$('shortcuts-reset-all').onclick = () => {
  stopRecording();
  localStorage.removeItem('shortcuts');
  for (const action of Object.keys(SHORTCUTS)) { shortcutWarning(action); drawShortcut(action); }
  drawSnap();
};
// Before the palette's own capture listener, so a key pressed while recording is only recorded.
window.addEventListener('keydown', (event) => {
  if (!recordingShortcut) return;
  if (event.key === 'Tab') return stopRecording();
  event.preventDefault();
  event.stopImmediatePropagation();
  const { action } = recordingShortcut;
  if (event.key === 'Escape') return stopRecording();
  const combo = comboOf(event);
  if (!combo) return;
  if (!event.ctrlKey && !event.altKey) return shortcutWarning(action, t('settings.shortcuts.need-modifier'));
  const clash = Object.keys(SHORTCUTS).find((other) => other !== action && shortcutOf(other) === combo);
  if (clash) return shortcutWarning(action, t('settings.shortcuts.clash', { name: shortcutName(clash) }));
  if (action === 'snap') setSnapShortcut(combo);
  else setShortcut(action, combo);
}, true);

const confirmsClose = () => localStorage.getItem('confirmClose') !== 'false';
const setConfirmsClose = (on) => localStorage.setItem('confirmClose', on);

const bypassOn = () => localStorage.getItem('bypassPermissions') === 'true';
const startsWithFrugal = () => localStorage.getItem('startWithFrugal') === 'true';
const sendsExcerpts = () => localStorage.getItem('aiSearchExcerpts') === 'true';
const setBypass = (on) => localStorage.setItem('bypassPermissions', on);
const adminOn = () => localStorage.getItem('runAsAdmin') === 'true';
// The Deck's own confirm(): native dialogs never show in this window.
function askConfirm(title, message, ok, danger = false) {
  const dialog = $('confirm-dialog');
  $('confirm-title').textContent = title;
  $('confirm-message').textContent = message;
  $('confirm-ok').textContent = ok;
  $('confirm-ok').classList.toggle('btn--accent', !danger);
  $('confirm-ok').classList.toggle('btn--danger', danger);
  dialog.returnValue = ''; // Esc and the backdrop leave the last value in place.
  dialog.showModal();
  return new Promise((resolve) => {
    dialog.addEventListener('close', () => resolve(dialog.returnValue === 'ok'), { once: true });
  });
}

// The close button in a dialog's head acts as Escape: the dialog's own cancel handling runs, then it closes.
document.addEventListener('click', (event) => {
  const dialog = event.target.closest('.mdl__close')?.closest('dialog');
  if (dialog?.open && dialog.dispatchEvent(new Event('cancel', { cancelable: true }))) dialog.close();
});

const askBypass = () => askConfirm(t('dialog.bypass.title'), t('dialog.bypass.text'), t('badge.bypass.label'), true);
const askAdmin = () => askConfirm(t('dialog.admin.title'), t('dialog.admin.text'), t('dialog.admin.action'), true);
const askBoth = () => askConfirm(t('dialog.admin-bypass.title'), t('dialog.admin-bypass.text'), t('dialog.admin-bypass.action'), true);
// Bypass and administrator together are confirmed once, across restarts, until either setting is turned off.
// Declined, the chat starts without administrator rights.
const BOTH_ACCEPTED = 'adminBypassAccepted';
async function acceptBoth() {
  if (localStorage.getItem(BOTH_ACCEPTED) === 'true') return true;
  const accepted = await askBoth();
  if (accepted) localStorage.setItem(BOTH_ACCEPTED, 'true');
  return accepted;
}
const confirmAdmin = async (bypass, admin) => admin && (!bypass || await acceptBoth());

// Web links ask first; files open in their default app (main only opens ones that exist and do not run code).
async function openLink(uri, cwd) {
  if (/^https?:/i.test(uri) && !await askConfirm(t('dialog.link.title'), uri, t('dialog.link.action'))) return;
  deck.openLink(uri, cwd);
}
// Replaces xterm's confirm() for OSC 8 links, which Claude Code also writes for file:// paths.
const linkHandler = { allowNonHttpProtocols: true, activate: (_, uri) => openLink(uri) };
// Plain-text web links and file paths (absolute, or relative to the chat's folder, with an optional :line:col).
const LINK_PATTERN = /https?:\/\/[^\s"'<>()]*[^\s"'<>().,;:!?]|(?:[A-Za-z]:[\\/]|\.{0,2}[\\/]|[\w.-]+[\\/])[\w.\\/-]*\.\w+(?::\d+)*/g;
// frugal: columns follow string indices, so a line with wide characters before a link is off; links that wrap are not joined.
const linkProvider = (chat) => ({
  provideLinks(y, callback) {
    const line = chat.term.buffer.active.getLine(y - 1)?.translateToString(true) ?? '';
    const links = [...line.matchAll(LINK_PATTERN)].map((match) => ({
      text: match[0],
      range: { start: { x: match.index + 1, y }, end: { x: match.index + match[0].length, y } },
      activate: (_, text) => openLink(text, chat.cwd),
    }));
    callback(links.length ? links : undefined);
  },
});
// One flag per chat: what it was launched with, or what its details toggle asked for.
const chatBypass = (chat, handoff) => bypassOn() || (handoff ? Boolean(chats.get(handoff.from)?.bypassOn) : Boolean(chat?.bypassOn));
const chatAdmin = (chat, handoff) => adminOn() || (handoff ? Boolean(chats.get(handoff.from)?.adminOn) : Boolean(chat?.adminOn));

function askToClose(chat) {
  const dialog = $('close-dialog');
  $('close-message').textContent = t('dialog.close.message', { name: chat.name });
  $('close-skip').checked = false;
  dialog.returnValue = ''; // Esc and the backdrop leave the last value in place.
  dialog.showModal();
  return new Promise((resolve) => {
    dialog.addEventListener('close', () => {
      const confirmed = dialog.returnValue === 'close';
      // Only a confirmed close saves it: cancelling must not silence the next warning.
      if (confirmed && $('close-skip').checked) setConfirmsClose(false);
      resolve(confirmed);
    }, { once: true });
  });
}

async function closeChat(id, force = false) {
  const chat = chats.get(id);
  if (!chat) return;
  const live = chat.state === 'starting' || chat.state === 'running';
  if (live && !force && confirmsClose() && !await askToClose(chat)) return;
  if (live) deck.kill(id);
  stopCountdown(chat);
  clearTimeout(chat.settle);
  clearTimeout(chat.trustTimer);
  chat.earlier?.observer.disconnect();
  chat.earlier?.resize.disconnect();
  chat.term.dispose();
  chat.root.remove();
  chat.dock?.remove();
  chat.editPanel?.remove();
  if (![...chats.values()].some((other) => other !== chat && other.tab === chat.tab)) fadeOut(chat.tab); // A handoff in progress shares its tab.
  chats.delete(id);
  sendAttention();
  if (activeId === id) activate([...chats.keys()].pop() ?? null);
  else render();
}

deck.onData((id, data) => {
  const chat = chats.get(id);
  if (!chat) return;
  if (chat.held) chat.held.push(data);
  else chat.term.write(data, () => answerTrustPrompt(chat));
  if (chat.state === 'starting') {
    chat.state = 'running';
    chat.startedAt ??= Date.now();
    chat.voiceOn = voiceMode() === 'anthropic';
    render();
  }
});

// Claude Code animates a mark at the head of the terminal title while a turn runs (\u25d0 \u25d1 in 2.1.287, braille in older builds). It rests on \u2733
// when the turn ends and while a permission or question dialog waits, so a stop without the turn's end_turn record means it asks us.
const isBusyTitle = (title) => {
  const mark = /^(\S) /.exec(title)?.[1];
  return Boolean(mark) && mark !== '\u2733' && !/[\p{L}\p{N}]/u.test(mark);
};
// The end_turn record reaches the index a moment after the spinner stops.
const SETTLE_MS = 1500;
// Esc ends a turn without end_turn; a stop this soon after a key is taken as that.
const INTERRUPT_MS = 1000;

const seen = (chat) => chat.id === activeId && document.hasFocus();

let audioContext;
const notifyVolume = () => Number(localStorage.getItem('notifyVolume') ?? 50);

function chime(volume = notifyVolume()) {
  if (!volume) return;
  // Squared so the slider sounds even; 0.8 leaves headroom where the two notes overlap.
  const peak = 0.8 * (volume / 100) ** 2;
  audioContext ??= new AudioContext();
  if (audioContext.state === 'suspended') audioContext.resume();
  const start = audioContext.currentTime;
  for (const [frequency, offset] of [[659.25, 0], [830.61, 0.12]]) {
    const gain = audioContext.createGain();
    gain.gain.setValueAtTime(0.0001, start + offset);
    gain.gain.exponentialRampToValueAtTime(peak, start + offset + 0.02);
    gain.gain.exponentialRampToValueAtTime(0.0001, start + offset + 0.22);
    const oscillator = audioContext.createOscillator();
    oscillator.type = 'sine';
    oscillator.frequency.value = frequency;
    oscillator.connect(gain).connect(audioContext.destination);
    oscillator.start(start + offset);
    oscillator.stop(start + offset + 0.24);
  }
}

function drawAttention(chat) {
  chat.tab?.classList.toggle('is-attention', Boolean(chat.attention));
  for (const row of $('groups').querySelectorAll(`[data-session="${chat.id}"]`)) row.classList.toggle('is-attention', Boolean(chat.attention));
}

function setAttention(chat, on) {
  if (chat.attention === on) return;
  chat.attention = on;
  drawAttention(chat);
  sendAttention();
}

const sendAttention = () => deck.setAttention([...chats.values()].filter((chat) => chat.attention).length);

function setStatus(chat, status) {
  if (chat.status === status) return;
  const wasWorking = chat.status === 'working';
  chat.status = status;
  if ((status === 'waiting' || status === 'replied') && wasWorking && !seen(chat)) {
    setAttention(chat, true);
    chime();
    noticeChat(chat, status);
  }
  drawStatus(chat);
}

function infoTitleTip(chat) {
  return [chat.name, chat.title !== chat.name && chat.title].filter(Boolean).join('\n');
}

function onTitle(chat, title) {
  const text = title.replace(/^[^\p{L}\p{N}\s] /u, '');
  if (chat.title !== text) {
    chat.title = text;
    if (infoChatId === chat.id && !document.hidden && $('info-chat').open) {
      const detail = $('info-title');
      if (detail) detail.dataset.tip = infoTitleTip(chat);
    }
  }
  const busy = isBusyTitle(title);
  if (busy === chat.busy) return;
  chat.busy = busy;
  clearTimeout(chat.settle);
  if (busy) {
    chat.turnEnded = false;
    setStatus(chat, 'working');
    return;
  }
  const interrupted = Date.now() - chat.inputAt < INTERRUPT_MS;
  chat.settle = setTimeout(() => {
    if (chat.turnEnded) setStatus(chat, seen(chat) ? null : 'replied');
    else setStatus(chat, interrupted ? null : 'waiting');
  }, SETTLE_MS);
}

// Before the spinner stops, the stop's timer reads the flag; after it, this replaces the waiting guess.
deck.onTurnEnd((id) => {
  const chat = chats.get(id);
  if (!chat) return;
  // Every turn end comes before its own handoff block, so a turn after the block clears it and the block itself sets it again.
  savePendingHandoff(id, null);
  chat.turnEnded = true;
  if (!chat.busy && chat.status === 'waiting') setStatus(chat, seen(chat) ? null : 'replied');
});

window.addEventListener('focus', () => {
  const chat = chats.get(activeId);
  if (chat) setAttention(chat, false);
  if (chat) closeChatNotices(chat.id);
  if (chat?.status === 'replied') setStatus(chat, null);
});

function resetStatus(chat) {
  clearTimeout(chat.settle);
  clearTimeout(chat.trustTimer);
  chat.busy = false;
  chat.editPanel?.remove();
  chat.editPanel = null;
  releaseOutput(chat);
  setStatus(chat, null);
}

const IMAGE_FILE = /\.(png|jpe?g|gif|webp)$/i;
// A pasted image path turns into [Image #n] in place; other files and folders attach only as @"path", quoted for spaces (test 2).
const attachment = (file) => (IMAGE_FILE.test(file) ? `"${file}"` : `@"${file}"`);

function attach(chat, files) {
  if (!files.length || chat.state !== 'running') return;
  chat.term.paste(`${files.map(attachment).join(' ')} `);
  backToTerminal(chat);
  chat.term.focus();
}

stage.addEventListener('dragover', (event) => {
  if (chats.get(activeId)?.state !== 'running' || !event.dataTransfer.types.includes('Files')) return;
  event.preventDefault();
  event.dataTransfer.dropEffect = 'copy';
});

stage.addEventListener('drop', (event) => {
  const chat = chats.get(activeId);
  if (!chat || !event.dataTransfer.files.length) return;
  event.preventDefault();
  attach(chat, [...event.dataTransfer.files].map((file) => deck.pathForFile(file)).filter(Boolean));
});

// A side column's drag handle; side is 1 for a column on the left, -1 on the right. The terminal refits through the stage's ResizeObserver.
function columnResizer(resizer, panel, { min, max, base, variable, key, side }) {
  resizer.setAttribute('aria-valuemin', min);
  resizer.setAttribute('aria-valuemax', max);
  const setWidth = (width, save = true) => {
    const clamped = Math.round(Math.min(max, Math.max(min, width)));
    if (resizer.getAttribute('aria-valuenow') !== String(clamped)) {
      document.documentElement.style.setProperty(variable, `${clamped}px`);
      resizer.setAttribute('aria-valuenow', clamped);
    }
    if (save && localStorage.getItem(key) !== String(clamped)) localStorage.setItem(key, clamped);
  };
  const width = () => panel.getBoundingClientRect().width;
  resizer.onpointerdown = (event) => {
    if (event.button !== 0) return;
    resizer.setPointerCapture(event.pointerId);
    let next = width();
    const offset = event.clientX - side * next;
    let frame = 0;
    resizer.onpointermove = (move) => {
      next = side * (move.clientX - offset);
      if (frame) return;
      frame = requestAnimationFrame(() => {
        frame = 0;
        setWidth(next, false);
      });
    };
    resizer.onlostpointercapture = () => {
      cancelAnimationFrame(frame);
      resizer.onpointermove = null;
      setWidth(next);
    };
  };
  resizer.ondblclick = () => setWidth(base);
  resizer.onkeydown = (event) => {
    const next = { ArrowLeft: width() - 16 * side, ArrowRight: width() + 16 * side, Home: min, End: max }[event.key];
    if (next === undefined) return;
    event.preventDefault();
    setWidth(next);
  };
  setWidth(Number(localStorage.getItem(key)) || base);
}
columnResizer($('sidebar-resize'), document.querySelector('.side'), { min: 220, max: 520, base: 280, variable: '--sidebar-width', key: 'sidebarWidth', side: 1 });
columnResizer($('info-resize'), $('info-panel'), { min: 220, max: 560, base: 280, variable: '--info-width', key: 'infoWidth', side: -1 });

deck.onExit((id, code) => {
  const chat = chats.get(id);
  if (!chat) return;
  resetStatus(chat);
  chat.state = 'exited';
  chat.exitCode = code;
  render();
});

deck.onMeters((id, meters) => {
  const chat = chats.get(id);
  if (chat) {
    if (meters.context != null) chat.context = meters.context;
    for (const key of ['contextTokens', 'contextSize', 'inputTokens', 'outputTokens', 'model', 'effort', 'cost']) {
      if (meters[key] != null) chat[key] = meters[key];
    }
    drawChat(chat);
  }
  if (chats.has(activeId)) drawMeters();
});

deck.onRestarting((id) => {
  const chat = chats.get(id);
  if (!chat) return;
  chat.term.reset();
  resetStatus(chat);
  chat.state = 'starting';
  chat.trustUntil = null;
  chat.trustSent = null;
  render();
});

function setAccounts(state) {
  noticeAccounts(accountState, state);
  accountState = state;
  drawMeters();
  drawInfo(chats.get(activeId));
}

async function loadAccounts(refresh = false) {
  if (accountsLoading) {
    drawAccounts();
    await accountsLoading;
    if (accountsLoading) return;
  }
  accountsError = '';
  const request = async () => {
    if (refresh) await deck.refreshAccounts();
    return deck.getAccounts();
  };
  accountsLoading = request().catch(() => null);
  drawAccounts();
  const state = await accountsLoading;
  accountsLoading = null;
  if (state) setAccounts(state);
  else {
    accountsError = refresh
      ? t('account.error.refresh')
      : t('account.error.load');
    drawAccounts();
  }
}

// Frugal's sign-in notices: a badge beside New chat and a panel with each signed-out account. Cheap: one local python call, no model.
let notices = [];
let noticesKey = '';
let noticesSeq = 0;

async function loadNotices() {
  const seq = ++noticesSeq;
  let rows = [];
  try { rows = await deck.accountNotices('list', null, activeId); } catch { /* No python or no plugin: nothing to show. */ }
  if (seq === noticesSeq) drawNotices(loginNotices(rows));
}

function drawNotices(list) {
  const key = JSON.stringify([list, activeId]);
  if (key === noticesKey) return;
  noticesKey = key;
  notices = list;
  $('notices-open').hidden = !topBarOn('notices') || !list.length;
  $('notices-count').textContent = list.length ? tp('notices.count', list.length) : '';
  $('notices-status').hidden = true;
  $('notices-list').replaceChildren(...list.map(noticeRow));
  if (!list.length && $('notices').matches(':popover-open')) $('notices').hidePopover();
}

function noticeRow(entry) {
  const row = node('div', 'notice');
  const text = node('span', 'notice__name', entry.name);
  text.append(node('small', 'notice__meta', `${ACCOUNT_KINDS.get(entry.kind) ?? entry.kind} · ${t('account.signed-out')}`));
  const action = (label, tip, run, className = 'btn') => {
    const button = node('button', className, label);
    button.type = 'button';
    if (tip) button.dataset.tip = tip;
    button.onclick = () => run(button);
    return button;
  };
  const chat = chats.get(activeId);
  const hideChat = action(t('notices.hide-chat.label'), t('notices.hide-chat.tip'), (button) => hideNotice(entry, button, false));
  hideChat.disabled = !chat;
  row.append(text, node('div', 'notice__acts'));
  row.lastChild.append(
    ...(!keyKind(entry.kind) ? [action(t('account.steps.sign-in'), '', () => signInNotice(entry), 'btn btn--accent')] : []),
    hideChat,
    action(t('notices.hide-all.label'), t('notices.hide-all.tip'), (button) => hideNotice(entry, button, true)),
  );
  return row;
}

async function hideNotice(entry, button, everywhere) {
  const buttons = $('notices-list').querySelectorAll('button');
  for (const other of buttons) other.disabled = true;
  button.setAttribute('aria-busy', 'true');
  let failed = false;
  try { await deck.accountNotices('dismiss', entry.id, everywhere ? null : activeId); } catch { failed = true; }
  noticesKey = '';
  await loadNotices();
  if (failed) {
    $('notices-status').textContent = t('notices.error');
    $('notices-status').hidden = false;
  }
  for (const other of buttons) if (other.isConnected) { other.disabled = false; other.removeAttribute('aria-busy'); }
}

function signInNotice(entry) {
  const account = [...accountState.accounts, ...accountState.others].find((other) => other.id === entry.id);
  $('notices').hidePopover();
  signInAccount(account ?? (entry.kind === 'claude' ? { ...entry, kind: undefined } : entry), $('notices-open'));
}

$('notices').addEventListener('toggle', (event) => {
  if (event.newState === 'closed' && !settingsDialog.open && !accountDialog.open) chats.get(activeId)?.term.focus();
});
accountDialog.addEventListener('close', loadNotices);
window.addEventListener('focus', () => { if (!document.hidden) loadNotices(); });
loadNotices();

for (const id of ['accounts-state', 'settings-accounts-state', 'settings-keys-state', 'settings-use-state']) $(id).querySelector('button').onclick = () => loadAccounts(true);
deck.onAccounts(setAccounts);
loadAccounts();

$('usage').addEventListener('toggle', (event) => {
  if (event.newState === 'open') loadAccounts(true);
  else if (!settingsDialog.open) chats.get(activeId)?.term.focus();
});

let accountClock;
function updateAccountClocks() {
  const resets = document.querySelectorAll('#usage:popover-open [data-reset], #settings-dialog[open] section[data-section="accounts"]:not([hidden]) [data-reset]');
  for (const element of resets) {
    const text = resetLabel(Number(element.dataset.reset));
    if (element.textContent !== text) element.textContent = text;
  }
}
function syncAccountClock() {
  clearInterval(accountClock);
  if (document.hidden || !document.querySelector('#usage:popover-open, #settings-dialog[open] section[data-section="accounts"]:not([hidden])')) return;
  updateAccountClocks();
  accountClock = setInterval(updateAccountClocks, 30000);
}
$('usage').addEventListener('toggle', syncAccountClock);
settingsDialog.addEventListener('toggle', syncAccountClock);

let frame = 0;
new ResizeObserver(() => {
  if (frame) return;
  frame = requestAnimationFrame(() => {
    frame = 0;
    const chat = chats.get(activeId);
    if (chat) syncSize(chat);
  });
}).observe(stage);

const shortDate = new Intl.DateTimeFormat('en-US', { day: 'numeric', month: 'short' });
const openGroups = new Set();
try {
  const saved = JSON.parse(localStorage.getItem('openGroups'));
  if (Array.isArray(saved)) for (const key of saved) if (typeof key === 'string') openGroups.add(key);
} catch {}

function saveOpenGroups() {
  try {
    localStorage.setItem('openGroups', JSON.stringify([...openGroups]));
  } catch {}
}
let chatsById = new Map();
let restored = false;
let restoring = false;

// Tabs that come back on the next start: sessions only, since a sign-in or a chat with no message yet has nothing to resume.
function saveOpenChats() {
  if (!restored) return; // The first renders run before the saved tabs are back.
  try {
    // Tab order, so a handoff that took a tab's place comes back in it; chains keep the history of the chats that have one.
    const tabs = [...$('tabs').children];
    const rank = (chat) => (tabs.includes(chat.tab) ? tabs.indexOf(chat.tab) : tabs.length);
    const open = [...chats.values()].sort((a, b) => rank(a) - rank(b));
    const chains = Object.fromEntries(open.filter((chat) => chat.chain).map((chat) => [chat.id, chat.chain]));
    const saved = JSON.stringify({ ids: open.map((chat) => chat.id), chains, active: activeId });
    if (localStorage.getItem('openChats') !== saved) localStorage.setItem('openChats', saved);
  } catch {}
}

const reopensChats = () => localStorage.getItem('reopenChats') !== 'false';

async function restoreChats(index) {
  restoring = true;
  let saved = {};
  try {
    if (reopensChats()) saved = JSON.parse(localStorage.getItem('openChats')) ?? {};
  } catch {}
  const ids = Array.isArray(saved.ids) ? saved.ids.filter((id) => typeof id === 'string') : [];
  const sessions = new Map(index.sessions.map((session) => [session.id, session]));
  const missing = ids.filter((id) => !sessions.has(id));
  try {
    if (missing.length) {
      for (const session of await deck.getAllSessions(missing)) sessions.set(session.id, session);
    }
  } catch (error) {
    deck.debugLog('history', `Could not restore chats: ${error}`);
    return;
  } finally {
    restoring = false;
  }
  if (currentIndex !== index && !currentIndex.indexing && ids.some((id) => !sessions.has(id))) {
    return restoreChats(currentIndex);
  }
  if (index.indexing && ids.some((id) => !sessions.has(id))) return;
  const active = activeId ?? saved.active;
  for (const id of ids) {
    const session = sessions.get(id);
    const chain = saved.chains?.[id];
    if (session) resumeSession(session, Array.isArray(chain) ? chain.filter((earlier) => typeof earlier === 'string') : undefined);
  }
  if (chats.has(active)) activate(active);
  restored = true;
  saveOpenChats();
}
let drawnSignature = '';
let currentIndex;
const sidebarColors = { amber: 80, rose: 20, violet: 302, blue: 250, teal: 185, green: 145, sky: 220 };
const sidebarIconNames = [
  'folder', 'workspace', 'topic', 'terminal', 'file', 'chat', 'tasks', 'tools', 'palette',
  'sparkle', 'activity', 'bug', 'plug', 'puzzle', 'shield', 'lock', 'pin', 'bell', 'edit',
  'clock', 'cpu', 'link', 'attach', 'inbox',
];
const sidebarEmoji = {
  '🚀': 'rocket', '🧭': 'compass', '🌱': 'seedling', '⚡': 'lightning', '🌙': 'moon', '⭐': 'star', '🔥': 'fire', '✨': 'sparkle',
  '🪐': 'planet', '🛰️': 'satellite', '💡': 'light', '🛠️': 'tools', '🔧': 'wrench', '🔬': 'microscope', '💻': 'laptop', '⌨️': 'keyboard',
  '📁': 'folder', '📚': 'books', '📝': 'memo', '📌': 'pin', '📎': 'attach', '📦': 'box', '📊': 'chart', '🎯': 'target',
  '🎨': 'palette', '🎬': 'film', '🧩': 'puzzle', '🤖': 'robot', '🛡️': 'shield', '🔑': 'key', '💎': 'gem', '🏷️': 'tag',
  '🌍': 'earth', '🌊': 'wave', '⛰️': 'mountain', '☁️': 'cloud', '🍃': 'leaf', '🌵': 'cactus', '🐙': 'octopus', '🦊': 'fox',
};
const sidebarImageTypes = { png: 'image/png', jpg: 'image/jpeg', jpeg: 'image/jpeg', webp: 'image/webp', svg: 'image/svg+xml', gif: 'image/gif' };
const sidebarImages = new Map();
const iconPicker = $('sidebar-icon-picker');
const iconTabs = [...iconPicker.querySelectorAll('[role="tab"]')];
let iconTarget;

function sidebarIcon(target) {
  const icons = currentIndex?.sidebarIcons?.[target.kind] ?? {};
  return Object.entries(icons).find(([name]) => name.toLowerCase() === target.name.toLowerCase())?.[1];
}

function sidebarColor(target) {
  const colors = Object.keys(sidebarColors);
  let hash = 0;
  for (const letter of target.name.toLowerCase()) hash = (Math.imul(hash, 31) + letter.codePointAt(0)) >>> 0;
  return colors[hash % colors.length];
}

function sidebarMark(target, custom, imageUrl) {
  const tile = target.kind === 'workspace';
  const mark = node('span', tile ? 'sidebar-mark sidebar-mark--tile' : 'sidebar-mark');
  mark.setAttribute('aria-hidden', 'true');
  if (tile) mark.style.setProperty('--tile-hue', sidebarColors[custom?.color] ?? sidebarColors[sidebarColor(target)]);
  const fallback = custom?.type === 'icon' && sidebarIconNames.includes(custom.value) ? custom.value : target.fallback;
  mark.append(custom?.type === 'emoji' ? node('span', 'sidebar-mark__emoji', custom.value) : icon(fallback));
  if (custom?.type === 'image') {
    if (imageUrl) {
      const img = Object.assign(node('img'), { src: imageUrl, alt: '' });
      mark.replaceChildren(img);
    } else {
      if (!sidebarImages.has(custom.value)) {
        const request = window.__TAURI__.core.invoke('sidebar_icon_image', { file: custom.value }).catch((error) => {
          sidebarImages.delete(custom.value);
          deck.debugLog('ui', `sidebar icon image failed: ${error}`);
        });
        sidebarImages.set(custom.value, request);
      }
      sidebarImages.get(custom.value).then(async (url) => {
        if (!url) return;
        const img = Object.assign(node('img'), { src: url, alt: '' });
        if (await img.decode().then(() => true, () => false)) mark.replaceChildren(img);
      });
    }
  }
  return mark;
}

const sidebarRow = (key) => $('groups').querySelector(`.ws[data-tree-key="${CSS.escape(key)}"] > summary`);
const iconRowKey = (target) => target.kind === 'workspace' ? spaceKey(target.name) : target.name;
const iconLabel = (type, value) => t(`sidebar.icon.label.${type === 'emoji' ? sidebarEmoji[value] : value}`);

function sidebarIconMenu(target, summary) {
  return [{ label: t('sidebar.icon.change'), icon: 'palette', run: () => openIconPicker(target, summary) }];
}

function selectIconTab(tab) {
  for (const option of iconTabs) {
    const selected = option === tab;
    option.setAttribute('aria-selected', String(selected));
    option.tabIndex = selected ? 0 : -1;
    $(option.getAttribute('aria-controls')).hidden = !selected;
  }
  placeIconPicker();
}

function placeIconPicker() {
  if (!iconPicker.matches(':popover-open') || !iconTarget) return;
  const row = sidebarRow(iconRowKey(iconTarget));
  const side = row?.closest('.side')?.getBoundingClientRect();
  const margin = 8;
  iconPicker.style.left = `${Math.max(margin, Math.min((side?.right ?? 0) + margin, innerWidth - iconPicker.offsetWidth - margin))}px`;
  iconPicker.style.top = `${Math.max(margin, Math.min(row?.getBoundingClientRect().top ?? margin, innerHeight - iconPicker.offsetHeight - margin))}px`;
}

function iconChoice(target, type, value, color, selected) {
  const button = Object.assign(node('button', 'btn btn--ghost btn--icon'), { type: 'button' });
  const label = iconLabel(type, value);
  button.setAttribute('aria-label', label);
  button.dataset.tip = label;
  if (selected === undefined) {
    button.append(sidebarMark(target, { type, value, color }));
  } else {
    button.setAttribute('aria-pressed', String(selected));
    button.append(type === 'emoji' ? node('span', 'sidebar-mark__emoji', value) : icon(value));
  }
  button.onclick = () => savePickedIcon(target, { type, value, color });
  return button;
}

function drawIconChoices(target) {
  $('sidebar-icon-current').replaceChildren(sidebarMark(target, target.custom));
  $('sidebar-icon-reset').hidden = !target.custom;
  const color = target.custom?.color ?? sidebarColor(target);
  // Line choices use the same marks as groups. Workspace tiles preview the current swatch above.
  const lineChoices = sidebarIconNames.map((value) =>
    iconChoice(target, 'icon', value, color, target.custom?.type === 'icon' && target.custom.value === value));
  $('sidebar-line-choices').replaceChildren(...lineChoices);
  $('sidebar-icon-colors').hidden = target.kind !== 'workspace';
  $('sidebar-icon-swatches').replaceChildren(...Object.entries(sidebarColors).map(([value, hue]) => {
    const button = Object.assign(node('button', 'btn btn--ghost btn--icon sidebar-swatch'), { type: 'button' });
    button.dataset.tip = iconLabel('color', value);
    button.setAttribute('aria-label', button.dataset.tip);
    button.setAttribute('aria-pressed', String(value === color));
    button.style.setProperty('--tile-hue', hue);
    button.onclick = () => savePickedIcon(target, { ...(target.custom ?? { type: 'icon', value: target.fallback }), color: value }, null, false);
    return button;
  }));
  drawEmojiChoices(target);
}

function drawEmojiChoices(target) {
  const normalize = (text) => text.toLocaleLowerCase(currentLanguage()).normalize('NFD').replace(/\p{M}/gu, '');
  const query = normalize($('sidebar-emoji-search').value.trim());
  const items = Object.entries(sidebarEmoji).filter(([emoji, key]) =>
    emoji.includes(query) || key.includes(query) || normalize(iconLabel('emoji', emoji)).includes(query));
  const color = target.custom?.color ?? sidebarColor(target);
  $('sidebar-emoji-choices').replaceChildren(...items.map(([emoji]) =>
    iconChoice(target, 'emoji', emoji, color, target.custom?.type === 'emoji' && target.custom.value === emoji)));
  $('sidebar-emoji-empty').hidden = items.length > 0;
}

function iconStatus(key, values, error = false, id = 'sidebar-icon-status') {
  const status = $(id);
  status.textContent = key ? t(key, values) : '';
  status.classList.toggle('sidebar-icon-error', error);
  placeIconPicker();
}

async function savePickedIcon(target, icon, upload = null, close = true) {
  if (iconTarget !== target || target.saving) return;
  target.saving = true;
  iconStatus('sidebar.icon.saving');
  try {
    await window.__TAURI__.core.invoke('sidebar_icon_set', { kind: target.kind, name: target.name, icon, upload });
    if (iconTarget !== target) return;
    if (close) {
      iconPicker.hidePopover();
      sidebarRow(iconRowKey(target))?.querySelector('button:last-child')?.focus({ preventScroll: true });
    } else {
      target.custom = icon;
      drawIconChoices(target);
      $('sidebar-icon-swatches').querySelector('[aria-pressed="true"]')?.focus({ preventScroll: true });
      iconStatus();
    }
  } catch (error) {
    if (iconTarget === target) iconStatus('sidebar.icon.error.save', { error }, true);
  } finally {
    target.saving = false;
  }
}

function openIconPicker(target, summary) {
  iconTarget = { ...target, custom: sidebarIcon(target) };
  $('sidebar-icon-target').textContent = target.label;
  $('sidebar-emoji-search').value = '';
  $('sidebar-image-file').value = '';
  $('sidebar-image-file').removeAttribute('aria-invalid');
  $('sidebar-image-preview').hidden = true;
  $('sidebar-icon-generate').disabled = false;
  $('sidebar-icon-generate').removeAttribute('aria-busy');
  iconStatus();
  iconStatus(null, null, false, 'sidebar-image-status');
  iconStatus(null, null, false, 'sidebar-generate-status');
  iconStatus(null, null, false, 'sidebar-saved-status');
  drawIconChoices(iconTarget);
  loadIconLibrary(iconTarget);
  selectIconTab(iconTabs[0]);
  iconPicker.showPopover({ source: summary.querySelector('button:last-child') });
  placeIconPicker();
  iconTabs[0].focus({ preventScroll: true });
}

for (const tab of iconTabs) tab.onclick = () => selectIconTab(tab);
iconPicker.querySelector('[role="tablist"]').onkeydown = (event) => {
  const index = iconTabs.indexOf(event.target);
  if (index < 0 || !['ArrowRight', 'ArrowLeft', 'Home', 'End'].includes(event.key)) return;
  event.preventDefault();
  const next = event.key === 'Home' ? 0 : event.key === 'End' ? iconTabs.length - 1
    : (index + iconTabs.length + (event.key === 'ArrowRight' ? 1 : -1)) % iconTabs.length;
  selectIconTab(iconTabs[next]);
  iconTabs[next].focus();
};
iconPicker.addEventListener('beforetoggle', (event) => {
  if (event.newState === 'closed') iconTarget = undefined;
});
iconPicker.onkeydown = (event) => {
  if (event.key !== 'Escape' || !iconTarget) return;
  event.preventDefault();
  const key = iconRowKey(iconTarget);
  iconPicker.hidePopover();
  sidebarRow(key)?.querySelector('button:last-child')?.focus({ preventScroll: true });
};
$('sidebar-icon-close').onclick = () => {
  const key = iconRowKey(iconTarget);
  iconPicker.hidePopover();
  sidebarRow(key)?.querySelector('button:last-child')?.focus({ preventScroll: true });
};
$('sidebar-icon-reset').onclick = () => savePickedIcon(iconTarget, null);
$('sidebar-emoji-search').oninput = () => {
  drawEmojiChoices(iconTarget);
  placeIconPicker();
};
window.addEventListener('resize', placeIconPicker);

$('sidebar-image-file').onchange = async (event) => {
  const target = iconTarget;
  const input = event.target;
  const file = input.files[0];
  $('sidebar-image-preview').hidden = true;
  input.removeAttribute('aria-invalid');
  iconStatus(null, null, false, 'sidebar-image-status');
  if (!file) return;
  const ext = file.name.split('.').pop()?.toLowerCase();
  const stillCurrent = () => iconTarget === target && input.files[0] === file;
  try {
    if (!Object.hasOwn(sidebarImageTypes, ext)) throw 'sidebar.icon.error.format';
    if (file.size > 2 * 1024 * 1024) throw 'sidebar.icon.error.size';
    let content = file;
    if (ext === 'svg') {
      const root = new DOMParser().parseFromString(await file.text(), 'image/svg+xml').documentElement;
      if (root.localName !== 'svg' || root.namespaceURI !== 'http://www.w3.org/2000/svg' || root.querySelector('parsererror')) throw 'sidebar.icon.error.format';
      content = new XMLSerializer().serializeToString(root);
    } else {
      const bytes = new Uint8Array(await file.slice(0, 16).arrayBuffer());
      const header = String.fromCharCode(...bytes);
      const valid = ext === 'png' ? header.slice(0, 8) === String.fromCharCode(137, 80, 78, 71, 13, 10, 26, 10)
        : ext === 'gif' ? header.startsWith('GIF87a') || header.startsWith('GIF89a')
        : ext === 'webp' ? header.startsWith('RIFF') && header.slice(8, 12) === 'WEBP'
        : bytes[0] === 255 && bytes[1] === 216 && bytes[2] === 255;
      if (!valid) throw 'sidebar.icon.error.format';
    }
    const blob = new Blob([content], { type: sidebarImageTypes[ext] });
    if (blob.size > 2 * 1024 * 1024) throw 'sidebar.icon.error.size';
    const url = await new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => resolve(reader.result);
      reader.onerror = () => reject('sidebar.icon.error.decode');
      reader.readAsDataURL(blob);
    });
    const image = Object.assign(new Image(), { src: url });
    await image.decode().catch(() => { throw 'sidebar.icon.error.decode'; });
    if (!stillCurrent()) return;
    const picked = () => ({ type: 'image', value: ext, color: target.custom?.color ?? sidebarColor(target) });
    $('sidebar-image-sample').replaceChildren(sidebarMark(target, picked(), url));
    $('sidebar-image-name').textContent = file.name;
    $('sidebar-image-apply').onclick = () => savePickedIcon(target, picked(), url.slice(url.indexOf(',') + 1));
    $('sidebar-image-preview').hidden = false;
  } catch (error) {
    if (!stillCurrent()) return;
    input.setAttribute('aria-invalid', 'true');
    iconStatus(typeof error === 'string' ? error : 'sidebar.icon.error.decode', {}, true, 'sidebar-image-status');
  }
  placeIconPicker();
};

// Generated icons are sanitized SVG from Rust. They show as an image, so currentColor is set to a fixed ink before they are used.
const generatedInk = '#d5d9df';
const iconSvgUrl = (svg) => `data:image/svg+xml;base64,${btoa(svg.replaceAll('currentColor', generatedInk))}`;

function generatedChoice(target, entry, number) {
  const item = node('li', 'sidebar-icon-suggestion');
  const pick = Object.assign(node('button', 'btn btn--ghost btn--icon'), { type: 'button' });
  const label = `${t('sidebar.icon.label.generated')} ${number}`;
  pick.setAttribute('aria-label', label);
  pick.dataset.tip = label;
  const picked = { type: 'image', value: 'svg', color: target.custom?.color ?? sidebarColor(target) };
  const url = iconSvgUrl(entry.svg);
  pick.append(sidebarMark(target, picked, url));
  pick.onclick = () => savePickedIcon(target, picked, url.slice(url.indexOf(',') + 1));
  const remove = Object.assign(node('button', 'btn btn--ghost btn--icon sidebar-icon-remove'), { type: 'button' });
  remove.setAttribute('aria-label', t('sidebar.icon.remove'));
  remove.dataset.tip = t('sidebar.icon.remove');
  remove.append(icon('x'));
  remove.onclick = () => removeSavedIcon(target, entry);
  item.append(pick, remove);
  return item;
}

// The top list is the icons just generated, or the saved ones for this name; "Saved" below holds the rest of the library.
function drawGenerated(target) {
  const library = target.library ?? [];
  const top = target.fresh ?? library.filter((entry) => entry.name.toLowerCase() === target.name.toLowerCase());
  const shown = new Set(top.map((entry) => entry.id));
  const rest = library.filter((entry) => !shown.has(entry.id));
  let number = 0;
  $('sidebar-icon-suggestions').replaceChildren(...top.map((entry) => generatedChoice(target, entry, ++number)));
  $('sidebar-icon-saved').replaceChildren(...rest.map((entry) => generatedChoice(target, entry, ++number)));
  $('sidebar-saved-heading').hidden = rest.length === 0;
  $('sidebar-saved-empty').hidden = !target.library || library.length > 0;
  const key = top.length ? 'sidebar.icon.generate-new' : 'sidebar.icon.suggest';
  const button = $('sidebar-icon-generate');
  button.dataset.i18n = key;
  button.textContent = t(key);
  placeIconPicker();
}

async function loadIconLibrary(target) {
  target.library = null;
  $('sidebar-icon-retry').hidden = true;
  iconStatus('sidebar.icon.loading', {}, false, 'sidebar-generate-status');
  drawGenerated(target);
  try {
    const library = await window.__TAURI__.core.invoke('sidebar_icon_library');
    if (iconTarget !== target) return;
    target.library = library;
    if (!target.generating) iconStatus(null, null, false, 'sidebar-generate-status');
  } catch (error) {
    if (iconTarget !== target) return;
    $('sidebar-icon-retry').hidden = false;
    iconStatus('sidebar.icon.error.library', { error }, true, 'sidebar-generate-status');
  }
  drawGenerated(target);
}

async function removeSavedIcon(target, entry) {
  try {
    await window.__TAURI__.core.invoke('sidebar_icon_library_remove', { id: entry.id });
  } catch (error) {
    if (iconTarget === target) iconStatus('sidebar.icon.error.remove', { error }, true, 'sidebar-saved-status');
    return;
  }
  const fresh = target.fresh?.some((item) => item.id === entry.id);
  const without = (list) => list?.filter((item) => item.id !== entry.id);
  target.library = without(target.library);
  target.fresh = without(target.fresh);
  if (iconTarget === target) {
    iconStatus(null, null, false, 'sidebar-saved-status');
    drawGenerated(target);
    $('sidebar-icon-generate').focus({ preventScroll: true });
  }
  showUndo(t('sidebar.icon.removed'), async () => {
    try {
      await window.__TAURI__.core.invoke('sidebar_icon_library_add', { name: entry.name, svg: entry.svg, at: entry.at });
    } catch (error) {
      if (iconTarget === target) iconStatus('sidebar.icon.error.remove', { error }, true, 'sidebar-saved-status');
      else showUndo(t('sidebar.icon.error.remove', { error }), null, true);
      return;
    }
    if (!target.library) return;
    target.library = [...target.library, entry].sort((a, b) => b.at - a.at);
    if (fresh) target.fresh = [...target.fresh, entry];
    if (iconTarget === target) drawGenerated(target);
  });
}

$('sidebar-icon-retry').onclick = () => loadIconLibrary(iconTarget);

$('sidebar-icon-generate').onclick = async (event) => {
  const target = iconTarget;
  if (!summaries.enabled()) {
    iconStatus('sidebar.icon.error.disabled', {}, true, 'sidebar-generate-status');
    return;
  }
  const button = event.currentTarget;
  button.disabled = true;
  button.setAttribute('aria-busy', 'true');
  target.generating = true;
  iconStatus('sidebar.icon.generating', {}, false, 'sidebar-generate-status');
  const context = target.chats().slice(0, 20).map((chat) => ({
    title: chat.title?.slice(0, 160),
    summary: [chat.autoTitle, chat.aiTitle].find((value) => value && value !== chat.title)?.slice(0, 160),
  }));
  try {
    const text = JSON.stringify({ [target.kind]: target.label, chats: context });
    const icons = await window.__TAURI__.core.invoke('sidebar_icon_generate', { text, name: target.name });
    if (iconTarget !== target) return;
    target.fresh = icons;
    target.library = [...icons, ...(target.library ?? []).filter((old) => !icons.some((entry) => entry.id === old.id))];
    drawGenerated(target);
    iconStatus(null, null, false, 'sidebar-generate-status');
    if (document.activeElement === button || document.activeElement === document.body) {
      if (!$('sidebar-icon-panel-generate').hidden) $('sidebar-icon-suggestions').querySelector('button')?.focus();
    }
  } catch (error) {
    if (iconTarget === target) iconStatus('sidebar.icon.error.generate', { error }, true, 'sidebar-generate-status');
  } finally {
    target.generating = false;
    if (iconTarget === target) {
      button.disabled = false;
      button.removeAttribute('aria-busy');
    }
  }
};

const sidebarDays = () => ['7', '30', '90', '0'].find((days) => days === localStorage.getItem('sidebarDays')) ?? '0';
const NO_TOPIC = 'No topic';
let sessionView = localStorage.getItem('sessionView') === 'topics' ? 'topics' : 'folders';

function readGroupOrder() {
  try {
    const order = JSON.parse(localStorage.getItem('groupOrder'));
    return Array.isArray(order) ? order : [];
  } catch {
    return [];
  }
}

function saveGroupOrder(order) {
  try {
    localStorage.setItem('groupOrder', JSON.stringify(order));
  } catch {
    // Ordering stays for this session only.
  }
}

// Workspaces and groups share one order, so either can sit before the other at any level.
let compareKeys = () => 0;
const spaceKey = (name) => `workspace:${name}`;

function orderGroups(tree) {
  const keys = [];
  const collect = (spaces) => {
    for (const workspace of spaces) {
      keys.push(spaceKey(workspace.name), ...workspace.groups.map(([key]) => key));
      collect(workspace.spaces);
    }
  };
  collect(tree.workspaces);
  keys.push(...tree.groups.map(([key]) => key));
  const saved = readGroupOrder();
  const missing = keys.filter((key, index) => !saved.includes(key) && keys.indexOf(key) === index);
  if (missing.length) {
    saved.unshift(...missing);
    saveGroupOrder(saved);
  }
  const rank = new Map(saved.map((key, index) => [key, index]));
  compareKeys = (a, b) => (a === NO_TOPIC) - (b === NO_TOPIC) || rank.get(a) - rank.get(b);
}

// Child workspaces and groups in their shared order; a workspace's own chats follow them.
function branchElements(spaces, groups, byTopic) {
  return [
    ...spaces.map((workspace) => [spaceKey(workspace.name), () => workspaceElement(workspace, byTopic)]),
    ...groups.map(([key, list]) => [key, () => groupElement(key, list, byTopic)]),
  ].sort(([a], [b]) => compareKeys(a, b)).map(([, make]) => make());
}

const workspaceCount = (workspace) => workspace.chats.length + workspace.groups.reduce((total, [, list]) => total + list.length, 0) + workspace.spaces.reduce((total, child) => total + workspaceCount(child), 0);

// The filtered list's top level is inside the selected workspace.
const parentSpace = (element) => element.parentElement?.closest('.ws')?.dataset.workspace ?? filteredWorkspace?.name ?? '';

function placeGroup(key, workspace) {
  if (key.startsWith('workspace:')) deck.setWorkspaceParent(key.slice('workspace:'.length), workspace);
  else deck.setWorkspace(key, workspace);
}

function placeChat(chat, { workspace, group }) {
  for (const s of currentIndex.sessions) {
    if (s.chatId !== chat.chatId) continue;
    if (group !== undefined) deck.setGroup(s.id, group);
    deck.organize(s.id, { pinned: chat.pinned, space: workspace ?? '', tags: chat.tags });
  }
}

let draggedGroup = null;
let dropTarget = null;

function clearDropTarget() {
  dropTarget?.classList.remove('is-drop-before', 'is-drop-after', 'is-drop-into');
  dropTarget = null;
}

function moveGroup(from, to, before) {
  if (from === to) return;
  const order = readGroupOrder().filter((key) => key !== from);
  const index = order.indexOf(to);
  if (index === -1) return;
  order.splice(before ? index : index + 1, 0, from);
  saveGroupOrder(order);
  drawnSignature = '';
  renderSessions(currentIndex);
}

let draggedChat = null;

function configureChatDrag(row, chat) {
  row.draggable = true;
  row.addEventListener('dragstart', (event) => {
    draggedChat = chat;
    event.dataTransfer.effectAllowed = 'move';
    event.dataTransfer.setData('text/plain', chat.title);
  });
  row.addEventListener('dragend', () => {
    clearDropTarget();
    draggedChat = null;
  });
}

// Over a row's middle a drop goes into it: anything into a workspace, a chat into a group. Over its edges a group or
// workspace goes before or after it, joining the workspace that row sits in.
function dropZone(event, summary, group, key) {
  const intoSpace = key.startsWith('workspace:');
  const intoGroup = !intoSpace && key !== NO_TOPIC && sessionView === 'topics';
  if (draggedChat) return intoSpace || intoGroup ? 'into' : null;
  if (!draggedGroup || draggedGroup.group === group || draggedGroup.group.contains(group)) return null;
  const { top, height } = summary.getBoundingClientRect();
  const y = (event.clientY - top) / height;
  if (intoSpace && y > 0.25 && y < 0.75) return 'into';
  return y < 0.5 ? 'before' : 'after';
}

function configureGroupDrag(summary, group, key) {
  summary.draggable = true;
  summary.addEventListener('dragstart', (event) => {
    draggedGroup = { key, group };
    event.dataTransfer.effectAllowed = 'move';
    event.dataTransfer.setData('text/plain', key);
    group.classList.add('is-dragging');
  });
  summary.addEventListener('dragend', () => {
    group.classList.remove('is-dragging');
    clearDropTarget();
    draggedGroup = null;
  });
  summary.addEventListener('dragover', (event) => {
    const zone = dropZone(event, summary, group, key);
    if (!zone) return;
    event.preventDefault();
    if (dropTarget !== summary) {
      clearDropTarget();
      dropTarget = summary;
    }
    summary.classList.toggle('is-drop-before', zone === 'before');
    summary.classList.toggle('is-drop-after', zone === 'after');
    summary.classList.toggle('is-drop-into', zone === 'into');
    summary.dataset.dropZone = zone;
  });
  summary.addEventListener('dragleave', (event) => {
    if (event.relatedTarget && group.contains(event.relatedTarget)) return;
    if (dropTarget === summary) clearDropTarget();
  });
  summary.addEventListener('drop', (event) => {
    if ((!draggedGroup && !draggedChat) || dropTarget !== summary) return;
    event.preventDefault();
    const zone = summary.dataset.dropZone;
    const chat = draggedChat;
    const from = draggedGroup?.key;
    const fromParent = draggedGroup && parentSpace(draggedGroup.group);
    clearDropTarget();
    draggedGroup = null;
    draggedChat = null;
    if (chat) {
      placeChat(chat, key.startsWith('workspace:') ? { workspace: key.slice('workspace:'.length) } : { group: key });
      return;
    }
    if (zone === 'into') {
      placeGroup(from, key.slice('workspace:'.length));
      return;
    }
    const target = parentSpace(group);
    if (target !== fromParent) placeGroup(from, target);
    moveGroup(from, key, zone === 'before');
  });
}

// sessions: how many a chat holds, shown only past one.
function sessionTip(session, sessions) {
  const rows = [
    [t('session.folder'), session.missing ? t('session.folder-removed', { folder: session.cwd }) : session.cwd],
    [t('session.last-active'), resetExact.format(new Date(session.lastAt))],
    session.startedAt && session.startedAt !== session.lastAt && [t('session.started'), resetExact.format(new Date(session.startedAt))],
    session.turns && [tp('session.prompts', session.turns), String(session.turns)],
    sessions > 1 && [tp('session.sessions', sessions), String(sessions)],
  ].filter(Boolean);
  return [session.title, ...rows.map(([label, value]) => t('common.label-value', { label, value })), t('session.organize.tip')].join('\n');
}

const weekday = new Intl.DateTimeFormat('en-US', { weekday: 'short' });
function ageText(at) {
  const ms = Date.now() - at;
  if (ms < 60000) return t('sidebar.age.now');
  if (ms < 3600000) return t('sidebar.age.minutes', { count: Math.floor(ms / 60000) });
  if (ms < DAY_MS) return t('sidebar.age.hours', { count: Math.floor(ms / 3600000) });
  if (ms < 2 * DAY_MS) return t('sidebar.age.days', { count: 1 });
  return (ms < 7 * DAY_MS ? weekday : shortDate).format(at);
}
let sidebarClock;
function updateSidebarAges(root = $('groups')) {
  for (const age of root.querySelectorAll('[data-at]')) {
    if (age.closest('details:not([open])')) continue;
    const text = ageText(Number(age.dataset.at));
    if (age.textContent !== text) age.textContent = text;
  }
}
function startSidebarClock() {
  clearInterval(sidebarClock);
  if (document.hidden) return;
  updateSidebarAges();
  sidebarClock = setInterval(updateSidebarAges, 60000);
}
$('groups').addEventListener('toggle', (event) => {
  if (event.target.open && !document.hidden) updateSidebarAges(event.target);
}, true);

// side: a sidebar row, with a leading status icon and the chat's age at the end.
function sessionButton(session, side = false) {
  const button = document.createElement('button');
  button.type = 'button';
  button.className = side ? 'row session' : 'session';
  button.dataset.session = session.id;
  // The list redraws once a day per session, so the tip is read again from the index on each hover.
  const sessions = session.earlier ? session.earlier.length + 1 : 0;
  const refreshTip = () => {
    const latest = currentIndex?.sessions?.find((s) => s.id === session.id) ?? session;
    button.dataset.tip = sessionTip(latest, sessions);
  };
  button.dataset.tip = session.title;
  button.addEventListener('pointerover', refreshTip);
  button.addEventListener('focusin', refreshTip);
  const title = document.createElement('span');
  title.className = side ? 'session__title row__t' : 'session__title';
  title.textContent = session.title;
  if (side) button.append(icon('terminal'));
  button.append(title);
  if (session.tags.length) {
    const tags = document.createElement('span');
    tags.className = 'session__tags';
    tags.textContent = session.tags.map((tag) => `#${tag}`).join(' ');
    button.append(tags);
  }
  if (side) {
    const at = Date.parse(session.lastAt) || Number(session.lastAt);
    const age = node('span', 'count', ageText(at));
    age.dataset.at = at;
    button.append(age);
  }
  setRowStatus(button, chats.get(session.id)?.status);
  button.oncontextmenu = (event) => {
    event.preventDefault();
    openOrganize(session);
  };
  button.onclick = () => resumeSession(session);
  return button;
}

function addFolderLabel(row, session) {
  const folder = document.createElement('span');
  folder.className = 'session__folder';
  folder.textContent = folderName(session.cwd);
  folder.dataset.tip = session.cwd;
  row.append(folder);
  return row;
}

// The folder lives in the row's tip, so the title keeps the room up to the sessions button.
function chatElement(chat) {
  const first = sessionButton(chat, true);
  configureChatDrag(first, chat);
  if (!chat.earlier.length) return first;
  const container = document.createElement('div');
  container.className = 'chat';
  const history = document.createElement('details');
  history.className = 'chat__history';
  const key = `chat:${chat.chatId}`;
  history.open = openGroups.has(key);
  const n = chat.earlier.length;
  const summary = document.createElement('summary');
  summary.className = 'chat__more measured';
  summary.append(icon('chevron'), document.createTextNode(String(n)));
  const syncSummary = () => {
    const label = history.open ? t('chat.history.hide') : tp('chat.history.show', n);
    summary.setAttribute('aria-label', label);
    summary.dataset.tip = label;
  };
  syncSummary();
  history.ontoggle = () => {
    if (history.open) openGroups.add(key);
    else openGroups.delete(key);
    syncSummary();
  };
  history.append(summary, ...chat.earlier.map((session) => sessionButton(session, true)));
  container.append(first, history);
  return container;
}

// The line beside an open group or workspace folds it. The summary does the same from the keyboard.
function foldLine(details) {
  const line = node('div', 'tree-rail');
  line.ariaHidden = 'true';
  line.dataset.tip = t('sidebar.collapse');
  line.onclick = () => (details.open = false);
  return line;
}

const groupLimit = () => Math.max(1, Number(localStorage.getItem('groupLimit')) || 10);

// A group longer than the limit shows its first chats and a row that shows the rest.
function limitedChats(key, chats) {
  const limit = groupLimit();
  if (chats.length <= limit) return chats.map((chat) => chatElement(chat));
  const all = openGroups.has(`more:${key}`);
  const more = node('button', 'row more', all ? t('sidebar.show-less') : tp('sidebar.show-more', chats.length - limit));
  more.type = 'button';
  more.onclick = () => {
    if (all) openGroups.delete(`more:${key}`);
    else openGroups.add(`more:${key}`);
    drawnSignature = '';
    renderSessions(currentIndex);
  };
  return [...(all ? chats : chats.slice(0, limit)).map((chat) => chatElement(chat)), more];
}

function newChatButton(label, start) {
  const button = document.createElement('button');
  button.type = 'button';
  button.className = 'btn btn--icon group__new';
  button.append(icon('plus'));
  const text = t('sidebar.new-chat', { label });
  button.dataset.tip = text;
  button.setAttribute('aria-label', text);
  button.onclick = (event) => {
    event.preventDefault();
    button.closest('details').open = true;
    start();
  };
  return button;
}

function moreButton(label, items) {
  const button = document.createElement('button');
  button.type = 'button';
  button.className = 'btn btn--icon group__new';
  button.append(icon('more'));
  const text = t('sidebar.options', { label });
  button.dataset.tip = text;
  button.setAttribute('aria-label', text);
  button.onclick = (event) => {
    event.preventDefault();
    const { left, bottom } = button.getBoundingClientRect();
    openMenu(left, bottom + 4, items(), button);
  };
  return button;
}

function addMenu(summary, label, items) {
  summary.append(moreButton(label, items));
  summary.oncontextmenu = (event) => {
    event.preventDefault();
    openMenu(event.clientX, event.clientY, items());
  };
}

function renameOpenKey(from, to) {
  if (openGroups.delete(from)) {
    openGroups.add(to);
    saveOpenGroups();
  }
}

// The folder of a workspace's most recent chat, nested workspaces included.
const spaceFolder = (name) => currentIndex?.sessions.filter((s) => withinSpace(s.space ?? currentIndex.workspaces?.[chatsById.get(s.chatId)?.topic] ?? currentIndex.workspaces?.[s.cwd], name, currentIndex))
  .sort((a, b) => new Date(b.lastAt) - new Date(a.lastAt))[0]?.cwd;

function workspaceMenu(name) {
  const folder = spaceFolder(name);
  if (folder) fetchMcp({ workspace: name, folder }, 30_000);
  return [
    ...(folder ? [{ label: t('mcp.title'), icon: 'plug', run: () => openExtensions('mcp', { type: 'workspace', name, folder }) }] : []),
    { label: t('account.rename.menu'), icon: 'edit', run: () => ask({
      title: t('organize.rename.title', { name }),
      text: t('organize.workspace.rename-text'),
      value: name,
      names: spaceNames.filter((other) => other !== name),
      action: t('common.rename'),
      run: (to) => {
        if (to === name) return;
        renameOpenKey(`workspace:${name}`, `workspace:${to}`);
        deck.renameWorkspace(name, to);
      },
    }) },
    { label: t('organize.workspace.move'), icon: 'topic', run: () => openWorkspace(spaceKey(name), name) },
    { label: t('common.remove'), icon: 'trash', danger: true, run: () => ask({
      title: t('organize.remove.title', { name }),
      text: t('organize.workspace.remove-text'),
      action: t('common.remove'),
      danger: true,
      run: () => deck.deleteWorkspace(name),
    }) },
  ];
}

const sessionsOfGroup = (key) => currentIndex.sessions.filter((s) => chatsById.get(s.chatId)?.topic === key).map((s) => s.id);

function groupMenu(key, label, byTopic) {
  const move = { label: t('organize.workspace.move'), icon: 'topic', run: () => openWorkspace(key, label) };
  // A group's servers are listed from the folder of one of its chats.
  const folder = byTopic ? currentIndex.sessions.find((s) => chatsById.get(s.chatId)?.topic === key)?.cwd : key;
  const listScope = byTopic ? { group: key, folder } : { folder };
  // `claude mcp list` takes seconds per account: listing while the menu is open lets the dialog show it sooner.
  if (folder) fetchMcp(listScope, 30_000);
  const mcp = { label: t('mcp.title'), icon: 'plug', run: () => (byTopic ? openExtensions('mcp', { type: 'group', name: key, folder }) : openMcpDialog(listScope)) };
  if (!byTopic) return [move, mcp];
  const workspace = currentIndex.workspaces?.[key];
  const otherGroups = () => groupNames.filter((name) => name !== key).map((value) => ({ name: groupLabel(value), value }));
  return [
    { label: t('account.rename.menu'), icon: 'edit', run: () => ask({
      title: t('organize.rename.title', { name: label }),
      text: t('organize.group.rename-text'),
      value: key,
      names: otherGroups(),
      action: t('common.rename'),
      run: (to) => {
        if (to === key) return;
        renameOpenKey(key, to);
        deck.renameGroup(sessionsOfGroup(key), key, to);
      },
    }) },
    { label: t('organize.group.merge'), icon: 'merge', run: () => ask({
      title: t('organize.group.merge-title', { label }),
      text: t('organize.group.merge-text'),
      names: otherGroups(),
      action: t('organize.merge'),
      run: (to) => {
        if (to === key) return;
        renameOpenKey(key, to);
        deck.renameGroup(sessionsOfGroup(key), key, to);
      },
    }) },
    move,
    ...(folder ? [mcp] : []),
    { label: t('common.remove'), icon: 'trash', danger: true, run: () => ask({
      title: t('organize.remove.title', { name: label }),
      text: workspace ? t('organize.group.remove-in-workspace', { workspace }) : t('organize.group.remove-text'),
      action: t('common.remove'),
      danger: true,
      run: () => deck.deleteGroup(sessionsOfGroup(key), key),
    }) },
  ];
}

const groupLabel = (key) => key === NO_TOPIC ? t('sidebar.no-topic') : key;

// A group's or workspace's children, listed inside it beside its line.
function chatList(elements, className = 'chats') {
  const list = node('ul', className);
  list.append(...elements.map(listItem));
  return list;
}

function treeSummary(mark, label, count) {
  const summary = node('summary', 'row');
  const chevron = icon('chevron');
  chevron.classList.add('icon--sm', 'chev');
  summary.append(chevron, mark, node('span', 'row__t', label), node('span', 'count', count));
  return summary;
}

function treeElement(key, className) {
  const element = node('details', className);
  element.open = openGroups.has(key);
  element.dataset.treeKey = key;
  element.ontoggle = () => {
    if (!element.isConnected || element.open === openGroups.has(key)) return;
    if (element.open) openGroups.add(key);
    else openGroups.delete(key);
    saveOpenGroups();
  };
  return element;
}

function groupElement(key, chats, byTopic) {
  const group = treeElement(key, key === NO_TOPIC ? 'ws ws--none' : 'ws');
  const label = byTopic ? groupLabel(key) : folderName(key);
  const fallback = key === NO_TOPIC ? 'inbox' : byTopic ? 'topic' : 'folder';
  const target = { kind: 'group', name: key, label, fallback, chats: () => chats };
  const summary = treeSummary(sidebarMark(target, key === NO_TOPIC ? null : sidebarIcon(target)), label, chats.length);
  summary.dataset.tip = byTopic ? label : key;
  if (key !== NO_TOPIC) {
    summary.append(newChatButton(label, () => startChat(chats[0].cwd, byTopic ? key : undefined)));
    addMenu(summary, label, () => [...sidebarIconMenu(target, summary), ...groupMenu(key, label, byTopic)]);
  }
  group.append(summary, foldLine(group), chatList(limitedChats(key, chats)));
  configureGroupDrag(summary, group, key);
  return group;
}

function workspaceElement(workspace, byTopic) {
  const key = spaceKey(workspace.name);
  const group = treeElement(key, 'ws ws--workspace');
  group.dataset.workspace = workspace.name;
  const { name } = workspace;
  const target = {
    kind: 'workspace', name, label: name, fallback: 'workspace',
    chats: () => [...chatsById.values()].filter((chat) => withinSpace(
      chat.space ?? currentIndex.workspaces?.[byTopic ? chat.topic ?? NO_TOPIC : chat.cwd], name, currentIndex,
    )),
  };
  const summary = treeSummary(sidebarMark(target, sidebarIcon(target)), name, workspaceCount(workspace));
  summary.dataset.tip = name;
  summary.append(newChatButton(name, async () => startChat(target.chats()[0]?.cwd ?? spaceFolder(name) ?? await deck.defaultFolder(), undefined, name)));
  addMenu(summary, name, () => [...sidebarIconMenu(target, summary), ...workspaceMenu(name)]);
  group.append(
    summary,
    foldLine(group),
    chatList([...branchElements(workspace.spaces, workspace.groups, byTopic), ...limitedChats(key, workspace.chats)]),
  );
  configureGroupDrag(summary, group, key);
  return group;
}

function indexStatus({ indexing, sessions, error, progress }) {
  if (error) return t('sidebar.index.error', { error });
  if (indexing && progress?.total) return tp('sidebar.index.progress', progress.total, { done: progress.done.toLocaleString(), count: progress.total.toLocaleString(), percent: Math.floor(100 * progress.done / progress.total) });
  if (sessions.length) return '';
  return indexing ? t('sidebar.index.loading') : t('sidebar.index.empty');
}

function pinnedElement(sessions) {
  const section = document.createElement('section');
  section.className = 'pinned';
  const heading = document.createElement('h2');
  heading.className = 'pinned__title';
  heading.textContent = t('sidebar.pinned');
  section.append(heading, chatList(sessions.map((chat) => chatElement(chat)), 'chats chats--flat'));
  return section;
}

// True when workspace name is space or sits inside it, at any depth.
function withinSpace(name, space, index) {
  const parents = new Map(Object.entries(index.workspaceParents ?? {}).map(([child, parent]) => [child.toLowerCase(), parent]));
  for (let at = name, depth = 0; at && depth < 50; at = parents.get(at.toLowerCase()), depth++) {
    if (at.toLowerCase() === space.toLowerCase()) return true;
  }
  return false;
}

function* workspaceEntries(spaces, depth = 0) {
  for (const workspace of spaces.toSorted((a, b) => a.name.localeCompare(b.name, 'en-US'))) {
    yield { workspace, depth };
    yield* workspaceEntries(workspace.spaces, depth + 1);
  }
}

function drawSpaces(chats, index, treeSpaces, loose) {
  const parents = index.workspaceParents ?? {};
  const names = [
    ...treeSpaces.map(({ name }) => name),
    ...chats.map((chat) => chat.space),
    ...Object.values(index.workspaces ?? {}),
    ...Object.values(parents),
    ...Object.keys(parents),
  ].filter(Boolean);
  spaceNames = [...new Set(names)].sort((a, b) => a.localeCompare(b, 'en-US'));
  const { workspaces } = buildTree([], undefined, undefined, parents, names);
  spaceOptions = [
    { value: '', label: t('sidebar.all-workspaces'), icon: 'workspace' },
    { value: null, label: t('organize.workspace.placeholder'), icon: 'inbox' },
    ...Array.from(workspaceEntries(workspaces), ({ workspace, depth }) => ({
      value: workspace.name.toLowerCase(), label: workspace.name, icon: workspace.spaces.length ? 'workspace' : 'topic', depth, workspace,
    })),
  ];
  const chosen = spaceOptions.find((option) => option.value === spaceFilter) ?? spaceOptions[0];
  spaceFilter = chosen.value;
  filteredWorkspace = chosen.workspace;
  const counts = new Map(treeSpaces.map((workspace) => [workspace.name.toLowerCase(), workspaceCount(workspace)]));
  const countOf = (value) => (value === '' ? chats.length : value === null ? loose : counts.get(value) ?? 0);
  // Rebuilt only on a change: replacing the options closes an open picker.
  const view = JSON.stringify(spaceOptions.map(({ value, label, depth }) => [value, label, depth, countOf(value)]));
  if (view !== drawnSpaces) {
    drawnSpaces = view;
    for (const option of spaceSelect.querySelectorAll('option')) option.remove();
    spaceSelect.append(...spaceOptions.map(({ value, label, icon: name, depth = 0 }, index) => {
      const option = node('option');
      option.value = String(index);
      option.style.setProperty('--depth', depth);
      option.append(icon(name), node('span', 'row__t', label), node('span', 'count', countOf(value)));
      return option;
    }));
  }
  spaceSelect.value = String(spaceOptions.indexOf(chosen));
  spaceSelect.hidden = !spaceNames.length;
}

function drawGroupNames(index) {
  groupNames = [...new Set(index.sessions.map((session) => session.topic).filter(Boolean))].sort((a, b) => a.localeCompare(b, 'en-US'));
}

let drawnView;
const spaceSelect = $('space-filter');
let drawnSpaces = '';
let spaceFilter = '';
let filteredWorkspace;
let spaceNames = [];
let spaceOptions = [];
let groupNames = [];

function drawIndexStatus(index) {
  const status = indexStatus(index);
  $('index-status').hidden = !status;
  $('index-status').textContent = status;
  const progress = $('index-progress');
  progress.hidden = !(index.indexing && index.progress?.total);
  if (!progress.hidden) {
    progress.max = index.progress.total;
    progress.value = index.progress.done;
  }
}

function renderSessions(index) {
  const first = index.cached && !currentIndex?.cached;
  const started = first ? performance.now() : null;
  currentIndex = index;
  if (sidebarImages.size) {
    const files = new Set(Object.values(index.sidebarIcons ?? {}).flatMap((icons) =>
      Object.values(icons).filter((icon) => icon.type === 'image').map((icon) => icon.value)));
    for (const file of sidebarImages.keys()) if (!files.has(file)) sidebarImages.delete(file);
  }
  refreshHistories(index);
  for (const chat of chats.values()) {
    const session = chat.pendingSpace && index.sessions.find((s) => s.id === chat.id);
    if (!session) continue;
    deck.organize(session.id, { pinned: Boolean(session.pinned), space: chat.pendingSpace, tags: session.tags ?? [] });
    delete chat.pendingSpace;
  }
  if (!index.indexing && !index.error && localStorage.getItem('externalImported') === null) {
    localStorage.setItem('externalImported', 'true');
    if (localStorage.getItem('showExternal') !== 'false' && index.externalCount) {
      deck.getAllSessions().then((sessions) => deck.importSessions(sessions.filter((s) => !s.deck).map((s) => s.id)))
        .catch((error) => deck.debugLog('index', `Could not import external sessions: ${error}`));
    }
  }
  if ((index.cached || !index.indexing) && !restored && !restoring) restoreChats(index);
  drawIndexStatus(index);

  // Transcripts change every second during a turn; rebuilding only when the list changes keeps focus and scroll.
  const signature = `${sessionView}\n${index.modelJoins}\n${index.modelWorkspaces}\n${JSON.stringify(index.workspaces ?? {})}\n${JSON.stringify(index.workspaceParents ?? {})}\n${JSON.stringify(index.sidebarIcons ?? {})}\n${index.ambiguous.length}\n${index.sessions.map((s) => `${s.id}\n${s.chatId}\n${s.title}\n${s.cwd}\n${new Date(s.lastAt).toDateString()}\n${s.pinned}\n${s.deck}\n${s.space}\n${s.tags}\n${s.topic}\n${s.userGroup ?? ''}`).join('\n')}`;
  if (signature === drawnSignature) {
    updateExternalCount();
    return;
  }
  drawnSignature = signature;
  if (sortDialog.open) drawSortEstimate();

  const sessions = index.sessions.filter((s) => s.deck);
  const allChats = groupChats(sessions);
  chatsById.clear();
  for (const chat of allChats) chatsById.set(chat.chatId, chat);

  const byTopic = sessionView === 'topics';
  const keyOf = (chat) => (byTopic ? chat.topic ?? NO_TOPIC : chat.cwd);
  const tree = buildTree(allChats.filter((chat) => !chat.pinned), keyOf, index.workspaces, index.workspaceParents);
  const treeSpaces = Array.from(workspaceEntries(tree.workspaces), ({ workspace }) => workspace);
  drawSpaces(allChats, index, treeSpaces, tree.groups.reduce((total, [, list]) => total + list.length, 0));
  drawGroupNames(index);
  if (sortDialog.open && !$('sort-groups').hidden) drawSortGroups();
  const workspaceNames = filteredWorkspace && new Set(Array.from(workspaceEntries([filteredWorkspace]), ({ workspace }) => workspace.name.toLowerCase()));
  const pinned = allChats.filter((chat) => {
    if (!chat.pinned) return false;
    if (spaceFilter === '') return true;
    const name = chat.space ?? index.workspaces?.[keyOf(chat)];
    return workspaceNames ? workspaceNames.has(name?.toLowerCase()) : !name;
  });
  const selected = filteredWorkspace && treeSpaces.find(({ name }) => name.toLowerCase() === spaceFilter);
  const spaces = spaceFilter === '' ? tree.workspaces : selected?.spaces ?? [];
  const groups = filteredWorkspace ? selected?.groups ?? [] : tree.groups;
  orderGroups(tree);
  const focused = document.activeElement?.dataset?.session;
  const focusedRow = document.activeElement?.closest('.ws > summary');
  const focusedButton = focusedRow && [...focusedRow.querySelectorAll('button')].indexOf(document.activeElement);
  const list = $('groups');
  list.replaceChildren(
    ...(pinned.length ? [pinnedElement(pinned)] : []),
    ...(filteredWorkspace ? branchElements(spaces, groups, byTopic) : [
      ...(spaces.length ? [node('h2', 'sidebar-section-title', t('sidebar.workspaces')), ...branchElements(spaces, [], byTopic)] : []),
      ...(groups.length ? [node('h2', 'sidebar-section-title', t('sidebar.groups')), ...branchElements([], groups, byTopic)] : []),
    ]),
    ...(selected ? [chatList(limitedChats(spaceKey(selected.name), selected.chats), 'chats chats--flat')] : []),
  );
  // Only a change of view fades: the list also rebuilds while transcripts update.
  const view = JSON.stringify([sessionView, spaceFilter]);
  if (view !== drawnView) {
    drawnView = view;
    list.classList.remove('fade-in');
    void list.offsetWidth;
    list.classList.add('fade-in');
  }
  markActiveSession();
  if (focused) list.querySelector(`[data-session="${focused}"]`)?.focus();
  if (focusedRow) {
    const row = sidebarRow(focusedRow.parentElement.dataset.treeKey);
    (row?.querySelectorAll('button')[focusedButton] ?? row)?.focus({ preventScroll: true });
  }
  render();
  updateExternalCount();
  if (first) deck.debugLog('index', `Cached sidebar rendered ${index.sessions.length} sessions in ${Math.round(performance.now() - started)} ms`);
}

const palette = $('palette');
const paletteQuery = $('palette-query');
const paletteList = $('palette-list');
let paletteSessions = [];
let paletteRow = 0;
let paletteChoose = null;
// Message matches arrive after the title matches; an AI answer replaces both until the query changes.
let paletteFound = null;
let paletteAi = null;
let paletteError = '';
let paletteLoading = '';
let paletteSearch = 0;
let paletteTimer = 0;

function selectPaletteRow(index) {
  paletteRow = index;
  [...paletteList.children].forEach((row, i) => row.setAttribute('aria-selected', String(i === index)));
  const row = paletteList.children[index];
  if (row) {
    paletteQuery.setAttribute('aria-activedescendant', row.id);
    row.scrollIntoView({ block: 'nearest' });
  } else {
    paletteQuery.removeAttribute('aria-activedescendant');
  }
}

function chooseFromPalette(session) {
  palette.close();
  paletteChoose(session);
}

function paletteOption(session, index) {
  const row = sessionButton(session);
  const snippet = paletteFound?.get(session.id);
  if (snippet) row.append(node('span', 'session__snippet', snippet));
  row.id = `palette-option-${index}`;
  row.role = 'option';
  row.tabIndex = -1;
  row.onclick = () => chooseFromPalette(session);
  row.dataset.tip = session.title;
  row.oncontextmenu = null;
  return addFolderLabel(row, session);
}

// Until the search answers, titles are matched here; a filter such as folder: only means something to the search.
const PALETTE_FILTER = /\b(?:folder|account|file|tool|before|after):/i;
function drawPalette() {
  const byId = new Map(paletteSessions.map((session) => [session.id, session]));
  const titled = PALETTE_FILTER.test(paletteQuery.value) ? [] : matchSessions(paletteSessions, paletteQuery.value);
  const matches = paletteAi ?? (paletteFound ? [...paletteFound.keys()].map((id) => byId.get(id)).filter(Boolean) : titled);
  paletteList.replaceChildren(...matches.map(paletteOption));
  $('palette-empty').textContent = paletteLoading || paletteError || t('palette.empty');
  $('palette-state').hidden = matches.length > 0 && !paletteLoading && !paletteError;
  $('palette-retry').hidden = !paletteError;
  selectPaletteRow(matches.length ? 0 : -1);
}

function resetPaletteSearch() {
  paletteSearch += 1;
  clearTimeout(paletteTimer);
  paletteFound = null;
  paletteAi = null;
  paletteError = '';
  paletteLoading = '';
}

function searchMessages() {
  resetPaletteSearch();
  const query = paletteQuery.value.trim();
  const search = paletteSearch;
  paletteLoading = query.length >= 2 ? t('palette.searching-messages') : '';
  drawPalette();
  if (!paletteLoading) return;
  paletteTimer = setTimeout(async () => {
    if (!palette.open) return;
    const found = await deck.findMessages(query).catch((error) => (console.warn('Message search failed', error), null));
    if (search !== paletteSearch || !palette.open) return;
    paletteLoading = '';
    if (found) paletteFound = new Map(found.map(({ id, snippet }) => [id, snippet]));
    else {
      paletteError = t('palette.error.messages');
      $('palette-retry').onclick = searchMessages;
    }
    drawPalette();
  }, 200);
}

async function askAi() {
  const query = paletteQuery.value.trim();
  const button = $('palette-ask');
  if (!query || button.disabled || paletteQuery.readOnly) return;
  resetPaletteSearch();
  const search = paletteSearch;
  button.disabled = true;
  button.setAttribute('aria-busy', 'true');
  button.textContent = t('palette.ask.pending');
  paletteLoading = t('palette.searching-ai');
  drawPalette();
  const reply = await deck.searchAi({ effort: $('palette-effort').value, rename: false, excerpts: sendsExcerpts() }, query)
    .catch((error) => ({ error: String(error) }));
  button.disabled = false;
  button.removeAttribute('aria-busy');
  button.textContent = t('palette.ask.label');
  if (search !== paletteSearch || !palette.open) return;
  paletteLoading = '';
  if (reply.error) {
    console.warn('AI search failed', reply.error);
    paletteError = t('palette.error.ai');
    $('palette-retry').onclick = askAi;
  } else if (!reply.stopped) {
    const byId = new Map(paletteSessions.map((session) => [session.id, session]));
    paletteAi = (reply.ids ?? []).map((id) => byId.get(id)).filter(Boolean);
  }
  drawPalette();
}

$('palette-ask').onclick = askAi;

async function loadPalette(load) {
  resetPaletteSearch();
  const search = paletteSearch;
  paletteSessions = [];
  paletteQuery.readOnly = true;
  $('palette-ai').hidden = true;
  $('palette-sends').hidden = true;
  paletteLoading = t('palette.loading');
  drawPalette();
  let sessions;
  try {
    sessions = await load();
  } catch {
    sessions = null;
  }
  if (search !== paletteSearch || !palette.open) return;
  paletteLoading = '';
  if (!sessions) {
    paletteError = t('palette.error.load');
    $('palette-retry').onclick = () => loadPalette(load);
  } else {
    paletteSessions = sessions;
    paletteQuery.readOnly = false;
    $('palette-ai').hidden = load !== deck.getAllSessions;
    $('palette-sends').hidden = $('palette-ai').hidden;
  }
  drawPalette();
}

async function showPalette(load, choose, placeholder = t('palette.query.placeholder')) {
  if (palette.open) {
    palette.close();
    return;
  }
  paletteChoose = choose;
  paletteQuery.placeholder = placeholder;
  paletteQuery.value = '';
  $('palette-sends').textContent = sendsExcerpts() ? t('palette.privacy.excerpts') : t('palette.privacy.standard');
  palette.showModal();
  await loadPalette(load);
}

async function togglePalette() {
  await showPalette(deck.getAllSessions, resumeSession);
}

paletteQuery.oninput = searchMessages;

paletteQuery.onkeydown = (event) => {
  const count = paletteList.children.length;
  if (event.key === 'Enter' && event.ctrlKey && !$('palette-ai').hidden) {
    event.preventDefault();
    askAi();
  } else if (event.key === 'Enter') {
    event.preventDefault();
    paletteList.children[paletteRow]?.click();
  } else if (count && (event.key === 'ArrowDown' || event.key === 'ArrowUp')) {
    event.preventDefault();
    selectPaletteRow((paletteRow + (event.key === 'ArrowDown' ? 1 : count - 1)) % count);
  }
};

// Capture phase: xterm must never see this key, and Ctrl+K stays with the TUI (delete to end of line).
window.addEventListener('keydown', (event) => {
  const palette = matchesShortcut(event, 'palette');
  const record = !document.querySelector('dialog:modal') && matchesShortcut(event, 'rec') && (recorderOn() || recorder.recording) && !$('record').disabled;
  if (!palette && !record) return;
  event.preventDefault();
  event.stopPropagation();
  if (event.repeat) return;
  if (palette) togglePalette();
  else toggleRecorder();
}, true);

let undoAction = null;
// status: a message with nothing to undo, so the bar shows no Undo button.
function showUndo(text, undo = null, status = false) {
  undoAction = undo;
  bindSummary($('undo-text'), 'notifications', text);
  $('undo-run').hidden = status;
  $('undo-bar').hidden = false;
  hideUndoLater();
}

// The bar goes away on its own: longer text and an Undo stay longer, and never while the pointer or focus is on it.
let undoTimer = 0;
function hideUndoLater() {
  clearTimeout(undoTimer);
  const bar = $('undo-bar');
  const ms = Math.max(5000, $('undo-text').textContent.length * 60) + ($('undo-run').hidden ? 0 : 5000);
  undoTimer = setTimeout(() => {
    if (bar.matches(':hover, :focus-within')) hideUndoLater();
    else bar.hidden = true;
  }, ms);
}

const organize = $('organize');
const workspaceDialog = $('workspace-dialog');
let organizing = null;
let movingGroup = null;

function openOrganize(session) {
  organizing = session;
  $('organize-title').textContent = session.title;
  const chat = chatsById.get(session.chatId) ?? session;
  $('organize-pinned').checked = chat.pinned;
  $('organize-space').value = chat.space ?? '';
  const group = chat.userGroup ?? chat.topic ?? '';
  setComboValue($('organize-group'), group, groupLabel(group));
  $('organize-group').dataset.prefill = group;
  $('organize-tags').value = chat.tags.join(', ');
  $('organize-unlink').hidden = !session.parentId;
  organize.showModal();
}

function openWorkspace(key, label) {
  movingGroup = key;
  $('workspace-title').textContent = label;
  $('workspace-name').value = (key.startsWith('workspace:') ? currentIndex?.workspaceParents?.[label] : currentIndex?.workspaces?.[key]) ?? '';
  workspaceDialog.showModal();
}

$('organize-form').onsubmit = () => {
  const value = {
    pinned: $('organize-pinned').checked,
    space: $('organize-space').value,
    tags: $('organize-tags').value.split(','),
  };
  const input = $('organize-group');
  const group = input.dataset.selectedValue ?? input.value;
  const groupChanged = group !== input.dataset.prefill;
  for (const s of currentIndex.sessions) {
    if (s.chatId === organizing.chatId) {
      deck.organize(s.id, value);
      if (groupChanged) deck.setGroup(s.id, group);
    }
  }
};
$('workspace-form').onsubmit = () => {
  if (movingGroup) placeGroup(movingGroup, $('workspace-name').value);
};
$('workspace-cancel').onclick = () => workspaceDialog.close();
$('organize-archive').onclick = () => {
  organize.close();
  const ids = currentIndex.sessions.filter((s) => s.chatId === organizing.chatId).map((s) => s.id);
  deck.setArchived(ids, true);
  showUndo(t('organize.archived'), () => deck.setArchived(ids, false));
};

// Newest first. A session that is not the first of its chat names that chat; opening one brings its chat back.
async function drawArchived() {
  const all = await deck.getAllSessions();
  const byId = new Map(all.map((s) => [s.id, s]));
  const archived = all.filter((s) => s.archived).sort((a, b) => b.archivedAt.localeCompare(a.archivedAt));
  $('archived-empty').hidden = archived.length > 0;
  $('archived-list').replaceChildren(...archived.map((session) => {
    const item = document.createElement('li');
    item.className = 'archived__item';
    const open = document.createElement('button');
    open.type = 'button';
    open.className = 'session';
    open.dataset.tip = session.cwd;
    const title = document.createElement('span');
    title.className = 'session__title';
    title.textContent = session.title;
    const from = document.createElement('span');
    from.className = 'session__folder';
    const chat = byId.get(session.chatId);
    from.textContent = session.chatId !== session.id && chat ? t('organize.archived-from', { title: chat.title }) : folderName(session.cwd);
    open.append(title, from);
    open.onclick = () => {
      $('archived-dialog').close();
      resumeSession(session);
    };
    const restore = document.createElement('button');
    restore.type = 'button';
    restore.className = 'btn';
    restore.textContent = t('organize.unarchive');
    restore.dataset.tip = t('organize.unarchive-tip');
    restore.onclick = () => {
      deck.setArchived([session.id], false);
      item.remove();
      $('archived-empty').hidden = $('archived-list').childElementCount > 0;
    };
    item.append(open, restore);
    return item;
  }));
}
$('archived').onclick = async () => {
  await drawArchived();
  $('archived-dialog').showModal();
};

const menu = $('menu');
let menuSource;
menu.addEventListener('beforetoggle', (event) => {
  if (event.newState === 'closed' && menuSource?.hasAttribute('aria-expanded')) menuSource.ariaExpanded = 'false';
});
settingsDialog.addEventListener('close', () => {
  if (settingsDialog.contains(menu)) menu.hidePopover();
});

// A source inside another popover nests the menu in it, so opening the menu leaves that popover open.
function openMenu(x, y, items, source) {
  if (menu.matches(':popover-open')) menu.hidePopover();
  // A menu inside a modal must be its descendant to receive focus and clicks.
  const parent = source?.closest('dialog') ?? document.body;
  if (menu.parentElement !== parent) parent.append(menu);
  menu.replaceChildren(...items.map(({ label, run, danger, checked, icon: glyph, separator, depth, tip }) => {
    if (separator) return Object.assign(node('div', 'menu__separator'), { role: 'separator' });
    const item = document.createElement('button');
    item.type = 'button';
    item.className = 'menu__item';
    item.role = checked === undefined ? 'menuitem' : 'menuitemradio';
    if (checked !== undefined) item.ariaChecked = String(checked);
    item.toggleAttribute('data-danger', Boolean(danger));
    item.textContent = label;
    if (tip) item.dataset.tip = tip;
    if (glyph) item.prepend(icon(glyph));
    if (depth) item.style.setProperty('--menu-depth', depth);
    item.onclick = () => {
      menu.hidePopover();
      run();
    };
    return item;
  }));
  menu.showPopover({ source });
  menuSource = source;
  if (source?.hasAttribute('aria-expanded')) source.ariaExpanded = 'true';
  menu.style.left = `${Math.min(x, innerWidth - menu.offsetWidth - 8)}px`;
  menu.style.top = `${Math.min(y, innerHeight - menu.offsetHeight - 8)}px`;
  menu.firstChild.focus();
}

menu.onkeydown = (event) => {
  if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
  event.preventDefault();
  const items = [...menu.querySelectorAll('.menu__item')];
  items[(items.indexOf(document.activeElement) + (event.key === 'ArrowDown' ? 1 : items.length - 1)) % items.length].focus();
};

const askDialog = $('ask-dialog');
let askRun = null;
let askNames = [];
let askReturn = false;

function ask({ title, text, value = null, names = [], action, danger = false, run }) {
  const input = $('ask-value');
  askReturn = $('usage').matches(':popover-open');
  $('ask-title').textContent = title;
  $('ask-text').textContent = text;
  $('ask-field').hidden = value === null;
  input.disabled = value === null;
  setComboValue(input, value ?? '');
  askNames = names;
  askRun = run;
  $('ask-submit').textContent = action;
  $('ask-submit').classList.toggle('btn--accent', !danger);
  $('ask-submit').classList.toggle('btn--danger', danger);
  askDialog.showModal();
  if (value !== null) input.select();
}

$('ask-form').onsubmit = () => {
  const input = $('ask-value');
  askRun((input.dataset.selectedValue ?? input.value).trim());
};
$('ask-cancel').onclick = () => askDialog.close();
// A question asked from the accounts panel returns to it.
askDialog.addEventListener('close', () => {
  if (askReturn && !$('usage').matches(':popover-open')) $('usage').showPopover();
});
$('usage-manage').onclick = () => {
  settingsSubs.accounts = 'accounts';
  openSettings('accounts');
};

// A translated group label can share its spelling with a user-defined group.
function setComboValue(input, value, label = value) {
  input.value = label;
  if (label === value) delete input.dataset.selectedValue;
  else input.dataset.selectedValue = value;
}

// The native datalist popup cannot be styled, so these fields share the app's list.
function attachCombo(input, names) {
  const list = document.createElement('div');
  list.id = `${input.id}-list`;
  list.className = 'menu combo';
  list.popover = 'manual';
  list.role = 'listbox';
  input.closest('label').after(list);
  input.style.anchorName = `--${list.id}`;
  list.style.positionAnchor = `--${list.id}`;
  input.role = 'combobox';
  input.setAttribute('aria-controls', list.id);
  input.setAttribute('aria-autocomplete', 'list');
  input.setAttribute('aria-expanded', 'false');
  let row = -1;
  const isOpen = () => list.matches(':popover-open');
  const close = () => {
    if (isOpen()) list.hidePopover();
    input.setAttribute('aria-expanded', 'false');
    input.removeAttribute('aria-activedescendant');
    row = -1;
  };
  const mark = (index) => {
    row = index;
    [...list.children].forEach((item, i) => item.setAttribute('aria-selected', String(i === index)));
    if (index < 0) return input.removeAttribute('aria-activedescendant');
    list.children[index].scrollIntoView({ block: 'nearest' });
    input.setAttribute('aria-activedescendant', list.children[index].id);
  };
  const open = (query) => {
    // An entry is a name, or { name, branch: 'mid' | 'last', pick } for a row of a tree; a search shows the rows flat.
    const matches = names().map((entry) => (typeof entry === 'string' ? { name: entry } : entry)).filter(({ name }) => name.toLowerCase().includes(query));
    list.replaceChildren(...matches.map(({ name, value = name, branch, pick }, i) => {
      const item = document.createElement('button');
      item.type = 'button';
      item.id = `${list.id}-${i}`;
      item.className = 'menu__item';
      if (branch && !query) item.classList.add('branch', ...(branch === 'last' ? ['branch--last'] : []));
      item.role = 'option';
      item.tabIndex = -1;
      item.textContent = name;
      item.onmousedown = (event) => event.preventDefault();
      item.onclick = () => {
        if (pick) pick();
        else setComboValue(input, value, name);
        close();
      };
      return item;
    }));
    if (!matches.length) return close();
    if (!isOpen()) list.showPopover();
    input.setAttribute('aria-expanded', 'true');
    mark(-1);
  };
  input.addEventListener('click', () => (isOpen() ? close() : open('')));
  input.addEventListener('input', () => {
    delete input.dataset.selectedValue;
    open(input.value.trim().toLowerCase());
  });
  input.addEventListener('blur', close);
  input.addEventListener('keydown', (event) => {
    if (event.key === 'ArrowDown' && !isOpen()) {
      event.preventDefault();
      open('');
    } else if (!isOpen()) {
      return;
    } else if (event.key === 'Escape') {
      event.preventDefault();
      close();
    } else if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault();
      const count = list.children.length;
      mark(event.key === 'ArrowDown' ? (row + 1) % count : (row <= 0 ? count : row) - 1);
    } else if (event.key === 'Enter' && row >= 0) {
      event.preventDefault();
      list.children[row].click();
    }
  });
}

attachCombo($('organize-space'), () => spaceNames);
// Each workspace with its groups under it: a workspace places the chat in it outside any group, a group places it in that group.
function placeTree() {
  const spaceOf = new Map(Object.entries(currentIndex?.workspaces ?? {}).map(([group, space]) => [group.toLowerCase(), space]));
  const place = (space, group) => () => {
    $('organize-space').value = space;
    setComboValue($('organize-group'), group, groupLabel(group));
  };
  return [
    ...spaceNames.flatMap((space) => {
      const groups = groupNames.filter((group) => spaceOf.get(group.toLowerCase()) === space);
      return [{ name: space, pick: place(space, '') }, ...groups.map((group, i) => ({ name: groupLabel(group), branch: i === groups.length - 1 ? 'last' : 'mid', pick: place('', group) }))];
    }),
    ...groupNames.filter((group) => !spaceNames.includes(spaceOf.get(group.toLowerCase()))).map((group) => ({ name: groupLabel(group), pick: place('', group) })),
  ];
}
attachCombo($('organize-group'), placeTree);
attachCombo($('workspace-name'), () => spaceNames);
attachCombo($('ask-value'), () => askNames);
$('organize-cancel').onclick = () => organize.close();
$('organize-link').onclick = () => {
  organize.close();
  const session = organizing;
  const otherChats = async () => groupChats(await deck.getAllSessions()).filter((c) => c.chatId !== session.chatId);
  showPalette(otherChats, (target) => {
    deck.link(session.chatId, target.id);
    showUndo(t('organize.linked', { title: target.title }));
  }, t('palette.link-prompt'));
};
$('organize-unlink').onclick = () => {
  organize.close();
  deck.link(organizing.id, null);
  showUndo(t('organize.unlinked'));
};
spaceSelect.onchange = () => {
  spaceFilter = spaceOptions[Number(spaceSelect.value)].value;
  drawnSignature = '';
  renderSessions(currentIndex);
};

const viewRadios = document.querySelectorAll('input[name="session-view"]');
const sortDialog = $('sort-dialog');
let sorting = false;

function setSessionView(view) {
  sessionView = view;
  localStorage.setItem('sessionView', view);
  for (const radio of viewRadios) radio.checked = radio.value === view;
  renderSessions(currentIndex);
}

// '' stands for the sessions with no topic. Checks survive redraws while the dialog is open.
const sortGroups = new Set();

function sortOptions() {
  const scope = $('sort-scope').value;
  return {
    model: $('sort-model').value,
    effort: $('sort-effort').value,
    rename: $('sort-rename').checked,
    notes: $('sort-notes').value,
    resort: scope === 'all',
    ...(scope === 'groups' && { groups: [...sortGroups].filter((name) => name === '' || groupNames.includes(name)) }),
  };
}

function chip(label, checked, onchange) {
  const input = Object.assign(node('input'), { type: 'checkbox', checked });
  input.onchange = onchange;
  const row = node('label', 'sort__chip');
  row.append(input, label);
  return { row, input };
}

// Groups as chips under their workspace; All checks or clears the section.
function drawSortGroups() {
  const spaceOf = new Map(Object.entries(currentIndex?.workspaces ?? {}).map(([group, space]) => [group.toLowerCase(), space]));
  const bySpace = new Map();
  for (const name of [...groupNames, '']) {
    const space = (name && spaceOf.get(name.toLowerCase())) || '';
    bySpace.set(space, [...(bySpace.get(space) ?? []), name]);
  }
  const spaces = [...bySpace].sort(([a], [b]) => (a === '') - (b === '') || a.localeCompare(b, 'en-US'));
  $('sort-group-list').replaceChildren(...spaces.map(([space, names]) => {
    const all = chip(t('sort.groups.all'), names.every((name) => sortGroups.has(name)), () => {
      for (const [name, { input }] of chips) {
        input.checked = all.input.checked;
        if (all.input.checked) sortGroups.add(name);
        else sortGroups.delete(name);
      }
      drawSortEstimate();
    });
    const chips = names.map((name) => [name, chip(groupLabel(name || NO_TOPIC), sortGroups.has(name), (event) => {
      if (event.target.checked) sortGroups.add(name);
      else sortGroups.delete(name);
      all.input.checked = names.every((other) => sortGroups.has(other));
      drawSortEstimate();
    })]);
    const head = node('div', 'sort__space-head');
    head.append(node('span', '', space || (spaces.length > 1 ? t('sort.groups.unassigned') : t('sort.groups.title'))), all.row);
    const list = node('div', space ? 'sort__chips sort__chips--tree' : 'sort__chips');
    list.append(...chips.map(([, { row }]) => {
      if (!space) return row;
      const branch = node('div', 'branch');
      branch.append(row);
      return branch;
    }));
    const section = node('section', 'sort__space');
    section.append(head, list);
    return section;
  }));
}

// Each model and effort shows what the run would cost with it.
function labelCosts(select, costs) {
  for (const option of select.options) {
    option.dataset.name ??= option.textContent;
    option.textContent = costs ? tp('sort.option-cost', costs[option.value], { name: option.dataset.name, count: compact.format(costs[option.value]) }) : option.dataset.name;
  }
}

// Time per session, learned from the last finished run with each model and effort. Measured on 2026-11-11 with 348 sessions,
// renaming on, through claude-sm: batches of 300 and 48 took 59.9 s and 9.9 s, so a call's start-up (~0.4 s) barely counts.
// frugal: only Sonnet at medium is measured; the others show no time until they have run once.
const SORT_PACE_MEASURED = { 'sonnet/medium': 200 };
const sortPaces = () => ({ ...SORT_PACE_MEASURED, ...JSON.parse(localStorage.getItem('sortPace') ?? '{}') });
const paceKey = (options) => `${options.model}/${options.effort}`;
const duration = (ms) => (ms < 60000 ? t('sort.time.short') : tp('sort.time.minutes', Math.round(ms / 60000)));
let sortRun = null;
let sortTicker = null;

// The bar follows finished batches and, once a pace is known, the clock; it never reaches the end before the run does.
function drawSortProgress() {
  const bar = $('sort-progress');
  bar.hidden = !sortRun;
  if (!sortRun) return;
  const { started, expected, done, total, label } = sortRun;
  const left = expected - (Date.now() - started);
  const share = Math.max(total ? done / total : 0, expected ? Math.min(1 - left / expected, 0.99) : 0);
  if (share) bar.value = share;
  else bar.removeAttribute('value');
  const sorted = total && tp('sort.progress.sorted', total, { done });
  const remaining = expected && (left > 0 ? t('sort.progress.remaining', { duration: duration(left) }) : t('sort.progress.almost-done'));
  sortStatus(label ?? ([sorted, remaining].filter(Boolean).join(' · ') || t('sort.progress.first-batch')));
}

function syncSortClock() {
  clearInterval(sortTicker);
  if (!sortDialog.open || document.hidden) return;
  drawSortProgress();
  if (sortRun) sortTicker = setInterval(drawSortProgress, 1000);
}
sortDialog.addEventListener('toggle', syncSortClock);

function trackSort(run) {
  sortRun = run && { started: Date.now(), expected: 0, done: 0, total: 0, ...run };
  syncSortClock();
}

function sortStatus(text, failed = false) {
  $('sort-status').hidden = !text;
  $('sort-status').textContent = text;
  $('sort-status').dataset.failed = failed;
}

// An error stays. Success clears after a few seconds, unless a later status replaced it.
const STATUS_MS = 4000;
const statusTimers = new Map();
function showStatus(id, text, failed = false) {
  const status = $(id);
  clearTimeout(statusTimers.get(id));
  status.textContent = text;
  status.hidden = !text;
  status.dataset.failed = failed;
  if (!text || failed) {
    statusTimers.delete(id);
    return;
  }
  statusTimers.set(id, setTimeout(() => {
    if (status.textContent !== text) return;
    showStatus(id, '');
  }, STATUS_MS));
}

async function drawSortEstimate() {
  if (sorting) return;
  const options = sortOptions();
  const [topics, workspaces] = await Promise.all([deck.estimateTopics(options), deck.estimateWorkspaces()]);
  const nest = $('sort-nest').checked && workspaces.groups > 0;
  $('workspace-code').disabled = !(workspaces.groups > 0);
  const extra = nest ? workspaces.tokens : 0;
  const plus = (costs) => costs && Object.fromEntries(Object.entries(costs).map(([key, value]) => [key, value + extra]));
  labelCosts($('sort-model'), plus(topics.byModel));
  labelCosts($('sort-effort'), plus(topics.byEffort));
  const tokens = topics.tokens + extra;
  const pace = sortPaces()[paceKey(options)];
  const time = pace && topics.sessions ? duration(pace * topics.sessions) : '';
  const sessions = topics.sessions && tp('sort.estimate.sessions', topics.sessions, { count: topics.sessions.toLocaleString('en-US') });
  const moving = nest && tp('sort.estimate.groups', workspaces.groups);
  const parts = sessions && moving ? t('sort.estimate.both', { sessions, moving }) : sessions || moving;
  $('sort-run').disabled = $('sort-code-run').disabled = !parts;
  const warning = $('sort-warning');
  const cost = $('sort-ai-cost');
  cost.textContent = '';
  if (options.groups?.length === 0 && !nest) {
    warning.textContent = t('sort.estimate.choose-group');
  } else if (parts) {
    warning.textContent = t('sort.estimate.local', { parts });
    const estimate = tp('sort.estimate.warning', tokens, { count: tokens.toLocaleString('en-US'), parts });
    cost.textContent = time ? t('sort.estimate.with-time', { estimate, duration: time }) : estimate;
  } else {
    warning.textContent = t('sort.estimate.nothing');
  }
  const join = await deck.estimateJoins();
  $('join-row').hidden = join.sessions === 0;
  if (join.sessions !== 0) {
    $('join-text').textContent = tp('sort.join.estimate', join.sessions, { tokens: join.tokens.toLocaleString('en-US') });
  }
  $('join-undo').hidden = !(currentIndex?.modelJoins > 0);
  $('workspace-undo').hidden = !(currentIndex?.modelWorkspaces > 0);
}

for (const radio of viewRadios) {
  radio.checked = radio.value === sessionView;
  radio.onchange = () => setSessionView(radio.value);
}
const debugConsole = $('debug-console');
const DEBUG_KEEP = 2000;
const settingsBody = settingsDialog.querySelector('.body');
const settingsTabs = [...settingsDialog.querySelectorAll('.nav .tab')];
const settingsSubs = {};
let settingsSection = 'general';
let settingsSpyHold = 0;
const settingsPaged = (name) => name === 'accounts' || name === 'extensions';
const settingsTab = (name, sub) => settingsTabs.find((tab) => tab.dataset.section === name && tab.dataset.sub === sub);
const settingsLabel = (tab) => t((tab.querySelector('.tab__t') ?? tab).dataset.i18n);

function expandSettingsTab(tab, expanded) {
  if (!tab.hasAttribute('aria-controls')) return;
  tab.setAttribute('aria-expanded', String(expanded));
  $(tab.getAttribute('aria-controls')).hidden = !expanded;
}

function showSettingsNav(name, sub) {
  const top = settingsTab(name);
  for (const tab of settingsTabs) {
    const active = tab.dataset.section === name && (!tab.dataset.sub || tab.dataset.sub === sub);
    if (active) tab.setAttribute('aria-current', tab.dataset.sub ? 'location' : 'page');
    else tab.removeAttribute('aria-current');
    expandSettingsTab(tab, tab === top);
  }
  // Providers shows one subsection at a time.
  if (name === 'accounts') for (const panel of settingsBody.querySelectorAll('section[data-section="accounts"] [data-subp]')) panel.hidden = panel.dataset.subp !== sub;
  $('settings-head-icon').setAttribute('href', top.querySelector('use').getAttribute('href'));
  const selected = settingsTab(name, sub);
  $('settings-head-title').textContent = selected && settingsPaged(name)
    ? `${settingsLabel(top)} › ${settingsLabel(selected)}` : settingsLabel(top);
  // Every Providers subsection is Frugal's: one tag by the title, not one per row.
  $('settings-head-tag').hidden = name !== 'accounts';
}

settingsDialog.querySelector('.nav').onclick = (event) => {
  const tab = event.target.closest('.tab');
  if (!tab || tab.disabled) return;
  const { section, sub } = tab.dataset;
  settingsSearch.value = '';
  searchedLoaded.clear();
  clearSettingsFilter();
  showSettingsSection(section, sub);
};
$('mcp-dialog').querySelector('.settings__nav').onclick = (event) => {
  const tab = event.target.closest('.settings__tab');
  if (tab) showMcpSection(tab.dataset.section);
};

const SETTINGS_MOVED = {
  notifications: ['general', 'notifications'], appearance: ['general', 'appearance'], permissions: ['general', 'permissions'],
  handoff: ['chats', 'handoff'], recorder: ['tools', 'rec'], voice: ['tools', 'dictation'], keys: ['shortcuts'],
  providers: ['accounts'], plugins: ['extensions', 'plugins'], mcp: ['extensions', 'mcp'],
  privacy: ['system', 'privacy'], performance: ['system', 'performance'], updates: ['system', 'updates'], activity: ['debug', 'activity'],
  frugal: ['chats', 'frugal'],
};

function jumpToSettingsSub(name, sub) {
  const panel = settingsBody.querySelector(`section[data-section="${name}"] [data-subp="${sub}"]`);
  if (!panel) return;
  settingsSpyHold = Date.now();
  panel.scrollIntoView({ block: 'start' });
  for (const flash of settingsBody.querySelectorAll('.is-flash')) flash.classList.remove('is-flash');
  void panel.offsetWidth;
  panel.classList.add('is-flash');
}

settingsBody.addEventListener('animationend', ({ target, animationName }) => {
  if (animationName === 'pv-flash') target.classList.remove('is-flash');
});
settingsBody.addEventListener('scroll', () => {
  const name = settingsSection;
  if (settingsPaged(name) || settingsSearch.value.trim() || Date.now() - settingsSpyHold < 200) return;
  const panels = [...settingsBody.querySelectorAll(`section[data-section="${name}"] [data-subp]`)];
  const top = settingsBody.getBoundingClientRect().top + 32;
  let panel = panels[0];
  for (const candidate of panels) if (candidate.getBoundingClientRect().top <= top) panel = candidate;
  if (settingsBody.scrollTop > 0 && settingsBody.scrollTop + settingsBody.clientHeight >= settingsBody.scrollHeight - 2) panel = panels.at(-1);
  if (!panel) return;
  settingsSubs[name] = panel.dataset.subp;
  for (const tab of settingsTabs.filter((each) => each.dataset.section === name && each.dataset.sub)) {
    if (tab.dataset.sub === panel.dataset.subp) tab.setAttribute('aria-current', 'location');
    else tab.removeAttribute('aria-current');
  }
});

function loadSection(name) {
  if (name === 'accounts' && settingsDialog.open) {
    loadLocalModels();
    loadAccounts(true);
    loadOrder();
    loadTraining();
  }
  if (settingsDialog.open) loadSettingsPanel(name);
  if (name === 'debug') debugConsole.scrollTop = debugConsole.scrollHeight;
  if (name === 'system' && !updatesBusy) {
    loadUpdates();
    pollClaudeVersion();
  }
  if (name === 'system' && !perfTimer && !perfWrite) loadPerf();
}
function showSettingsSection(name, sub) {
  stopRecording();
  if (Object.hasOwn(SETTINGS_MOVED, name)) [name, sub] = SETTINGS_MOVED[name];
  if (!settingsTab(name)) name = 'general';
  const jump = sub;
  sub ??= settingsSubs[name] ?? settingsTabs.find((tab) => tab.dataset.section === name && tab.dataset.sub)?.dataset.sub;
  settingsSection = name;
  settingsSubs[name] = sub;
  showSettingsNav(name, sub);
  for (const section of settingsBody.querySelectorAll(':scope > section[data-section]')) section.hidden = section.dataset.section !== name;
  settingsSpyHold = Date.now();
  settingsBody.scrollTop = 0;
  syncAccountClock();
  loadSection(name);
  if (jump && settingsDialog.open) jumpToSettingsSub(name, sub);
  localStorage.setItem('settingsSection', name);
  return name;
}

const SETTINGS_ITEMS = '.row, .settings__row, .acct, .ent, .form-area, .perf, .area, .feed';
// The search box keeps the rows, cards and groups that match, and the sections that hold any. A section whose tab matches stays whole.
function clearSettingsFilter() {
  for (const element of settingsDialog.querySelectorAll('.is-filtered')) element.classList.remove('is-filtered');
  $('settings-nomatch').hidden = true;
}
function applySettingsFilter() {
  const query = settingsSearch.value.trim().toLowerCase();
  if (!query) return;
  $('settings-head-tag').hidden = true;
  clearSettingsFilter();
  const matches = (element) => element.textContent.toLowerCase().includes(query);
  let any = false;
  for (const section of settingsDialog.querySelectorAll('.body > section[data-section]')) {
    const name = section.dataset.section;
    if (name === 'accounts') for (const panel of section.querySelectorAll('[data-subp]')) panel.hidden = false;
    const whole = settingsTabs.some((tab) => tab.dataset.section === name && !tab.disabled && settingsLabel(tab).toLowerCase().includes(query));
    let shown = whole;
    for (const item of section.querySelectorAll(SETTINGS_ITEMS)) {
      const hit = whole || matches(item);
      item.classList.toggle('is-filtered', !hit);
      shown ||= hit;
    }
    for (const group of section.querySelectorAll('.group, .settings__group, .account-kind')) {
      const items = [...group.querySelectorAll(SETTINGS_ITEMS)];
      const hit = whole || (items.length ? items.some((item) => !item.classList.contains('is-filtered')) : matches(group));
      group.classList.toggle('is-filtered', !hit);
      shown ||= hit;
    }
    section.hidden = !shown;
    any ||= shown;
    if (shown && !searchedLoaded.has(name)) {
      searchedLoaded.add(name);
      loadSection(name);
    }
  }
  $('settings-nomatch').hidden = any;
}
function searchSettings() {
  stopRecording();
  if (settingsSearch.value.trim()) return applySettingsFilter();
  searchedLoaded.clear();
  clearSettingsFilter();
  showSettingsSection(localStorage.getItem('settingsSection'));
}
function clearSettingsSearch() {
  if (!settingsSearch.value) return;
  settingsSearch.value = '';
  searchSettings();
}
settingsSearch.oninput = searchSettings;
settingsSearch.onkeydown = (event) => {
  if (event.key === 'Enter') event.preventDefault();
  if (event.key === 'Escape' && settingsSearch.value) {
    event.preventDefault();
    clearSettingsSearch();
  }
};
$('settings-search-clear').onclick = () => {
  clearSettingsSearch();
  settingsSearch.focus();
};
function loadSettingsPanel(name) {
  const frugal = ['chats', 'tools', 'system'].includes(name) || (name === 'accounts' && !$('settings-api-keys-backup').closest('[data-subp]').hidden);
  if (frugal && !frugalSettingsLoading) loadFrugalSettings();
  if (name === 'extensions') loadExtensions(settingsSubs.extensions);
  if (name === 'debug') openTasks();
}

const PERF_SAVE_MS = 400;
const PERF_FIELDS = [
  { field: 'cpu', min: 5, max: 100 },
  { field: 'ram', min: 5, max: 100 },
  { field: 'gpu', min: 0, max: 100, gpu: true },
  { field: 'parallel', min: 0, max: 16 },
];
let perf;
let perfMachine;
let perfCustom;
let perfLoading = false;
let perfTimer;
let perfWrite;
let perfRevision = 0;
const perfRadios = [...settingsDialog.querySelectorAll('[name="perf-mode"]')];
const perfInputs = [...settingsDialog.querySelectorAll('.read input')];
const perfScopes = [...settingsDialog.querySelectorAll('[name="perf-scope"]')];
const showPerfScope = () => {
  for (const radio of perfScopes) radio.checked = radio.value === perf.scope;
};
let perfEditing = false;
// The dial holds the presets; with none picked, the limits are the user's own.
const perfMode = () => perfRadios.find((radio) => radio.checked)?.value ?? 'custom';
const perfFields = () => PERF_FIELDS.filter((item) => !item.gpu || perfMachine.gpus.length);
const perfValue = (field, value) => (field !== 'parallel' ? t('common.percent', { percent: value }) : value ? String(value) : t('settings.performance.no-limit'));
const budgetText = (budget) => perfFields().map(({ field }) => `${t(`settings.performance.${field}`)} ${perfValue(field, budget[field])}`).join(' · ');
function machineText(machine) {
  const gpus = machine.gpus.map((gpu) => t('settings.performance.gpu-name', { name: gpu.name, vram: sizeText(gpu.vram_bytes, 1024) })).join(', ');
  const ram = machine.ram_bytes ? sizeText(machine.ram_bytes, 1024) : null;
  return [
    machine.cpu,
    machine.physical_cores
      ? t('settings.performance.cores-threads', { cores: tp('settings.performance.cores', machine.physical_cores), threads: tp('settings.performance.threads', machine.cores) })
      : tp('settings.performance.threads', machine.cores),
    ram && (machine.ram_kind ? `${ram} ${machine.ram_kind}` : t('settings.performance.ram-size', { ram })),
    gpus || t('settings.performance.no-gpu'),
  ].filter(Boolean).join(' · ');
}
function drawPerf() {
  const mode = perfMode();
  const custom = mode === 'custom';
  const budget = custom ? perfCustom : perf.presets[mode];
  $('perf-about').textContent = t(perfEditing ? 'settings.performance.custom.edit' : custom ? 'settings.performance.custom' : `settings.performance.${mode}.about`);
  $('perf-dial').classList.toggle('is-off', custom);
  $('perf-dial').style.setProperty('--p', Math.max(0, perfRadios.findIndex((radio) => radio.checked)) / (perfRadios.length - 1));
  const shown = perfFields().map(({ field }) => field);
  for (const input of perfInputs) {
    const { field } = input.dataset;
    input.closest('label').hidden = !shown.includes(field);
    input.readOnly = !perfEditing;
    // No limit reads as the ∞ placeholder; while editing it is the 0 that sets it.
    input.value = field === 'parallel' && !budget[field] && !perfEditing ? '' : Math.round(budget[field]);
  }
  $('perf-adjust').setAttribute('aria-pressed', perfEditing);
  $('perf-adjust').querySelector('span').textContent = t(perfEditing ? 'settings.performance.done' : 'settings.performance.adjust');
}
function showPerf() {
  perfCustom = perf.custom && { ...perf.custom };
  perfEditing = false;
  for (const radio of perfRadios) radio.checked = radio.value === perf.mode;
  const spec = machineText(perfMachine).split(' · ');
  $('perf-machine').replaceChildren(...spec.flatMap((part, index) => index ? [node('i'), part] : [part]));
  $('perf-idle').value = perf.idle_minutes;
  showPerfScope();
  drawPerf();
}
async function loadPerf() {
  if (perfLoading) return;
  perfLoading = true;
  const parts = ['perf-body', 'perf-machine', 'perf-suggest', 'perf-scope', 'perf-idle-row'].map($);
  // Coming back to the section refreshes the readings in place: only the first read hides the controls behind the loading state.
  const first = !perf || !perfMachine;
  if (first) {
    for (const part of parts) part.hidden = true;
    $('perf-state').replaceChildren(loadingState());
  }
  try {
    [perf, perfMachine] = await Promise.all([deck.perfGet(), deck.perfMachine()]);
    showPerf();
    if (first) {
      $('perf-state').replaceChildren();
      for (const part of parts) {
        part.hidden = false;
        part.classList.add('fade-in');
      }
    }
  } catch (error) {
    if (first) $('perf-state').replaceChildren(emptyState(t('settings.performance.error', { error }), loadPerf));
  } finally {
    perfLoading = false;
  }
}
async function writePerf(mode, custom) {
  const write = (perfWrite?.catch(() => {}) ?? Promise.resolve()).then(() => deck.perfSet(mode, custom));
  perfWrite = write;
  try {
    perf = await write;
  } finally {
    if (perfWrite === write) perfWrite = undefined;
  }
}
function savePerf() {
  clearTimeout(perfTimer);
  const revision = ++perfRevision;
  const mode = perfMode();
  const custom = perfCustom && { ...perfCustom };
  showStatus('perf-status', '');
  perfTimer = setTimeout(async () => {
    perfTimer = undefined;
    try {
      await writePerf(mode, custom);
      if (revision === perfRevision) showStatus('perf-status', t('common.saved'));
    } catch (error) {
      if (revision !== perfRevision) return;
      showStatus('perf-status', String(error), true);
      showPerf();
    }
  }, PERF_SAVE_MS);
}
for (const radio of perfRadios) {
  radio.onchange = () => {
    perfEditing = false;
    drawPerf();
    savePerf();
  };
}
$('perf-adjust').onclick = () => {
  const mode = perfMode();
  perfEditing = !perfEditing;
  if (!perfEditing) return drawPerf();
  if (mode !== 'custom') {
    if (!perfCustom) {
      const { cpu, ram, gpu, parallel } = perf.presets[mode];
      perfCustom = { cpu, ram, gpu, parallel };
    }
    for (const radio of perfRadios) radio.checked = false;
    savePerf();
  }
  drawPerf();
  perfInputs[0].select();
};
for (const input of perfInputs) {
  const { field } = input.dataset;
  const [min, max] = [Number(input.min), Number(input.max)];
  input.oninput = () => {
    const value = input.valueAsNumber;
    if (!perfEditing || !Number.isInteger(value) || value < min || value > max) return;
    perfCustom[field] = value;
    savePerf();
  };
  // Leaving the field brings an empty or out-of-range value back into range.
  input.onchange = () => {
    if (!perfEditing) return;
    const value = input.valueAsNumber;
    if (!Number.isNaN(value)) {
      perfCustom[field] = Math.min(max, Math.max(min, Math.round(value)));
      savePerf();
    }
    drawPerf();
  };
}
$('perf-scope').onchange = async ({ target }) => {
  showStatus('perf-status', '');
  try {
    perf = await deck.perfSetScope(target.value);
    showStatus('perf-status', t('common.saved'));
  } catch (error) {
    showStatus('perf-status', String(error), true);
    showPerfScope();
  }
};
$('perf-idle').onchange = async ({ target }) => {
  showStatus('perf-idle-status', '');
  try {
    perf = await deck.perfSetIdle(Number(target.value));
    showStatus('perf-idle-status', t('common.saved'));
  } catch (error) {
    showStatus('perf-idle-status', String(error), true);
    target.value = perf.idle_minutes;
  }
};
function busyPerf(button, busy) {
  button.disabled = busy;
  button.setAttribute('aria-busy', busy);
}
const perfSuggestButton = $('perf-suggest');
const perfSuggestion = $('perf-suggestion');
async function askPerf(profile) {
  perfSuggestion.replaceChildren(loadingState());
  perfSuggestion.hidden = false;
  busyPerf(perfSuggestButton, true);
  const reply = await deck.perfSuggest(profile).catch((error) => ({ error: String(error) }));
  busyPerf(perfSuggestButton, false);
  const restoreFocus = !settingsDialog.contains(document.activeElement);
  if (!reply.ok) {
    perfSuggestion.replaceChildren(emptyState(t('settings.performance.suggest.failed', { error: reply.error ?? '' }), () => askPerf(profile)));
    if (restoreFocus) perfSuggestion.querySelector('button').focus();
    return;
  }
  const { mode, custom, reason } = reply.suggestion;
  const budget = mode === 'custom' ? custom : perf.presets[mode];
  const cancel = node('button', 'btn', t('common.cancel'));
  const apply = node('button', 'btn btn--accent', t('common.apply'));
  cancel.type = apply.type = 'button';
  cancel.onclick = () => {
    perfSuggestion.hidden = true;
    perfSuggestion.replaceChildren();
    showStatus('perf-suggest-status', '');
    perfSuggestButton.focus();
  };
  apply.onclick = async () => {
    clearTimeout(perfTimer);
    perfTimer = undefined;
    ++perfRevision;
    busyPerf(apply, true);
    busyPerf(perfSuggestButton, true);
    cancel.disabled = true;
    $('perf-body').inert = true;
    showStatus('perf-suggest-status', '');
    try {
      await writePerf(mode, mode === 'custom' ? budget : perfCustom);
      showPerf();
      showStatus('perf-status', t('common.saved'));
      cancel.onclick();
    } catch (error) {
      apply.textContent = t('common.retry');
      showStatus('perf-suggest-status', t('settings.performance.apply-failed', { error }), true);
    } finally {
      $('perf-body').inert = false;
      cancel.disabled = false;
      busyPerf(apply, false);
      busyPerf(perfSuggestButton, false);
      if (!settingsDialog.contains(document.activeElement)) (perfSuggestion.hidden ? perfSuggestButton : apply).focus();
    }
  };
  const actions = node('div', 'organize__actions');
  actions.append(cancel, apply);
  const text = t('settings.performance.suggestion', { mode: t(`settings.performance.${mode}`), budgets: budgetText(budget) });
  perfSuggestion.replaceChildren(node('p', 'sort__warning', text), node('p', 'settings__hint', reason), actions);
  if (restoreFocus) apply.focus();
}
async function suggestPerf() {
  busyPerf(perfSuggestButton, true);
  perfSuggestion.hidden = false;
  perfSuggestion.replaceChildren(loadingState());
  showStatus('perf-suggest-status', '');
  let profile;
  try {
    profile = await deck.perfProfile();
  } catch (error) {
    perfSuggestion.replaceChildren(emptyState(t('settings.performance.suggest.failed', { error }), suggestPerf));
    return;
  } finally {
    busyPerf(perfSuggestButton, false);
  }
  perfSuggestion.hidden = true;
  perfSuggestion.replaceChildren();
  if (!settingsDialog.open || !perfSuggestButton.getClientRects().length) return;
  perfSuggestButton.focus();
  askPerf(profile);
}
perfSuggestButton.onclick = suggestPerf;

function updateExternalCount() {
  const n = currentIndex?.externalCount ?? 0;
  $('settings-external-count').textContent = n ? tp('settings.general.external.remaining', n) : t('settings.general.external.all');
  $('settings-import-external').disabled = n === 0;
}

async function openSettings(section = localStorage.getItem('settingsSection')) {
  const sub = Object.hasOwn(SETTINGS_MOVED, section) ? SETTINGS_MOVED[section][1] : undefined;
  settingsSearch.value = '';
  searchedLoaded.clear();
  clearSettingsFilter();
  section = showSettingsSection(section);
  $('settings-confirm-close').checked = confirmsClose();
  syncNotifySettings();
  $('settings-always-trust').checked = alwaysTrusts();
  $('settings-bypass').checked = bypassOn();
  $('settings-admin').checked = adminOn();
  $('settings-voice').value = voiceMode();
  $('settings-voice-model').value = voiceModel();
  $('settings-voice-language').value = voiceLanguage();
  showVoiceOptions();
  $('settings-roles').checked = await deck.getRoles();
  $('settings-mouse').checked = await deck.getMouse();
  $('settings-keep-transcripts').checked = await deck.getKeepTranscripts();
  loadRetention();
  $('settings-frugal').checked = startsWithFrugal();
  updateExternalCount();
  $('settings-ai-excerpts').checked = sendsExcerpts();
  $('settings-mic').checked = allowsMic();
  $('settings-clipboard').checked = allowsClipboard();
  $('settings-details-refresh').value = detailsRefresh();
  $('settings-handoff-mode').value = handoffMode();
  $('settings-handoff-auto').checked = handoffAuto();
  $('settings-handoff-delay').value = handoffDelay();
  syncHandoffDelay();
  $('settings-handoff-note').checked = handoffNotes();
  $('settings-accent').querySelector(`[value="${accentHue()}"]`).checked = true;
  $('settings-tooltips').value = tooltipPlacement();
  $('settings-reopen').checked = reopensChats();
  $('settings-recorder').checked = recorderOn();
  $('settings-snap').checked = snapOn();
  $('settings-recorder-bar').checked = toolBarOn('recorder');
  $('settings-snap-bar').checked = toolBarOn('snap');
  drawTopBarSettings();
  showSnapFolder();
  $('settings-volume').value = notifyVolume();
  drawSettingsVolume($('settings-volume'));
  $('settings-group-limit').value = groupLimit();
  $('settings-sidebar-days').value = sidebarDays();
  $('settings-debug').checked = localStorage.getItem('debugLog') === 'true';
  debugConsole.replaceChildren();
  debugConsole.dataset.empty = t('settings.debug.empty');
  showDebugLines(await deck.debugLines());
  if (!settingsDialog.open) {
    settingsDialog.showModal();
    if (section === 'accounts') {
      loadAccounts(true);
      loadOrder();
      loadTraining();
    }
    loadSettingsPanel(section);
    if (sub) jumpToSettingsSub(section, sub);
  }
  debugConsole.scrollTop = debugConsole.scrollHeight;
  loadActivity();
}

// Settings > Debug: the console shows debug.rs's last lines and follows new ones while the dialog is open.
function showDebugLines(lines) {
  const atEnd = debugConsole.scrollHeight - debugConsole.scrollTop - debugConsole.clientHeight < 24;
  for (const line of lines) {
    const entry = node('span');
    const [time, body] = /^(\S+)(\s.*)$/.exec(line)?.slice(1) ?? ['', line];
    if (time) entry.append(node('span', 't', time));
    entry.append(body, '\n');
    debugConsole.append(entry);
  }
  while (debugConsole.childNodes.length > DEBUG_KEEP) debugConsole.firstChild.remove();
  const count = debugConsole.childNodes.length;
  $('debug-count').textContent = t('settings.debug.lines', { count: count.toLocaleString(currentLanguage()) });
  if (atEnd) debugConsole.scrollTop = debugConsole.scrollHeight;
}
let pendingActivity = null;

async function loadActivity() {
  const live = [];
  pendingActivity = live;
  $('activity-log').replaceChildren();
  $('activity-log').hidden = true;
  $('activity-state').hidden = false;
  $('activity-status').textContent = t('settings.activity.loading');
  $('activity-status').dataset.failed = false;
  $('activity-retry').hidden = true;
  const entries = await deck.activityList().catch(() => null);
  if (pendingActivity !== live) return;
  pendingActivity = null;
  if (!entries) {
    showStatus('activity-status', t('settings.activity.error'), true);
    $('activity-retry').hidden = false;
    showActivity(live);
    return;
  }
  // The saved history can already include live entries delivered during the read.
  const key = ({ at, kind, text }) => JSON.stringify([at, kind, text]);
  const seen = new Set(entries.map(key));
  $('activity-status').textContent = t('settings.activity.empty');
  showActivity([...entries, ...live.filter((entry) => !seen.has(key(entry)))]);
}

$('activity-retry').onclick = loadActivity;

function showActivity(entries) {
  const activityLog = $('activity-log');
  for (const { at, kind, text } of entries) {
    const date = new Date(at);
    const time = node('time', '', date.toLocaleTimeString(currentLanguage(), { hour: '2-digit', minute: '2-digit', hourCycle: 'h23' }));
    time.dataset.tip = date.toLocaleString(currentLanguage());
    const symbol = { account: 'user', plugin: 'puzzle', mcp: 'plug', clean: 'check', states: 'alert' }[kind] ?? 'activity';
    const row = node('li');
    const marker = icon(symbol);
    if (kind === 'plugin' || kind === 'clean') marker.classList.add('ok');
    if (kind === 'mcp' || kind === 'states') marker.classList.add('warn');
    row.append(time, marker, node('span', '', text));
    activityLog.prepend(row);
  }
  activityLog.hidden = !activityLog.hasChildNodes();
  $('activity-state').hidden = !activityLog.hidden && $('activity-retry').hidden;
}
deck.onDebugLine((line) => {
  if ($('settings-dialog').open) showDebugLines([line]);
});
deck.onActivity((entry) => {
  if (!$('settings-dialog').open) return;
  if (pendingActivity) pendingActivity.push(entry);
  else showActivity([entry]);
});
$('settings-debug').onchange = (event) => {
  localStorage.setItem('debugLog', event.target.checked);
  deck.setDebug(event.target.checked);
};
$('debug-copy').onclick = async () => {
  try {
    await navigator.clipboard.writeText(debugConsole.textContent);
    showStatus('debug-status', t('settings.debug.copied'));
  } catch {
    showStatus('debug-status', t('settings.debug.copy-error'), true);
  }
};
$('debug-reveal').onclick = () => deck.debugReveal();

const configCall = (command, args) => window.__TAURI__.core.invoke(`config_${command}`, args);
const configExport = $('config-export');
const configConfirm = $('config-confirm');
const configUnlock = $('config-unlock');
const configImport = $('config-import');
const configResult = $('config-result');
const configPassword = $('config-export-password');
const configConfirmPassword = $('config-confirm-password');
const configSensitive = $('config-sensitive');
const configSubmitExport = $('config-submit-export');
let configSource = null;
let configDestination = null;
let configPlugins = [];
let configReload = false;

function configError(id, error = '') {
  const element = $(`config-${id}-error`);
  element.textContent = error;
  element.hidden = !error;
}

function configBusy(dialog, busy) {
  dialog.setAttribute('aria-busy', String(busy));
  for (const button of dialog.querySelectorAll('button')) button.disabled = busy;
}

function closeConfig(dialog) {
  if (dialog.getAttribute('aria-busy') === 'true') return;
  dialog.close();
  if (dialog === configConfirm) configSubmitExport.focus();
  if (dialog === configExport) configPassword.value = configConfirmPassword.value = '';
  if (dialog === configUnlock) $('config-import-password').value = '';
  if (dialog === configUnlock || dialog === configImport || dialog === configResult) configSource = null;
  if (dialog === configResult && configReload) location.reload();
}

for (const dialog of [configExport, configConfirm, configUnlock, configImport, configResult]) {
  dialog.oncancel = (event) => { event.preventDefault(); closeConfig(dialog); };
  for (const button of dialog.querySelectorAll('[data-config-close]')) {
    button.onclick = () => closeConfig(dialog);
  }
}

function syncConfigExport() {
  const sensitive = configSensitive.checked;
  for (const item of configExport.querySelectorAll('[data-config-sensitive]')) item.hidden = !sensitive;
  $('config-no-keys').hidden = $('config-stripped').hidden = sensitive;
  const mismatch = sensitive && configConfirmPassword.value !== '' && configPassword.value !== configConfirmPassword.value;
  const busy = configExport.getAttribute('aria-busy') === 'true';
  for (const field of [configPassword, configConfirmPassword]) field.disabled = busy || !sensitive;
  $('config-offline').disabled = configSensitive.disabled = busy;
  $('config-password-mismatch').hidden = !mismatch;
  configConfirmPassword.setAttribute('aria-invalid', String(mismatch));
  configSubmitExport.disabled = busy || (sensitive && (!configPassword.value || configPassword.value !== configConfirmPassword.value));
}

$('config-open-export').onclick = () => {
  $('config-offline').checked = configSensitive.checked = false;
  $('config-toast').hidden = true;
  configSubmitExport.textContent = t('config.export.action');
  configError('export');
  syncConfigExport();
  configExport.showModal();
};
configSensitive.onchange = () => {
  if (!configSensitive.checked) configPassword.value = configConfirmPassword.value = '';
  syncConfigExport();
};
configPassword.oninput = configConfirmPassword.oninput = syncConfigExport;
configSubmitExport.onclick = () => {
  if (!configSensitive.checked) { saveConfig(); return; }
  $('config-acknowledge').checked = false;
  $('config-export-everything').disabled = true;
  configConfirm.showModal();
};
$('config-acknowledge').onchange = () => {
  $('config-export-everything').disabled = !$('config-acknowledge').checked;
};
$('config-export-everything').onclick = () => {
  if (!$('config-acknowledge').checked) return;
  closeConfig(configConfirm);
  saveConfig();
};

async function saveConfig() {
  const sensitive = configSensitive.checked;
  configError('export');
  configBusy(configExport, true);
  syncConfigExport();
  try {
    const path = await configCall('pick', { save: true, encrypted: sensitive });
    if (!path) return;
    await configCall('export', { path, offline: $('config-offline').checked, sensitive, password: configPassword.value });
    configDestination = path;
    $('config-export-path').textContent = path;
    $('config-encrypted').hidden = !sensitive;
    configError('reveal');
    $('config-toast').hidden = false;
    configBusy(configExport, false);
    closeConfig(configExport);
    $('config-show-folder').focus();
  } catch (error) {
    configError('export', `${t('config.export.failed')} ${error}`);
    configSubmitExport.textContent = t('common.retry');
  } finally {
    configBusy(configExport, false);
    syncConfigExport();
  }
}
$('config-dismiss').onclick = () => {
  $('config-toast').hidden = true;
  $('config-open-export').focus();
};
$('config-show-folder').onclick = async () => {
  try { await configCall('reveal', { path: configDestination }); }
  catch (error) { configError('reveal', String(error)); }
};

function reviewConfig() {
  const { summary, encrypted, filename } = configSource;
  $('config-import-name').textContent = filename;
  const counts = {
    servers: summary.servers, plugins: summary.plugins, accounts: summary.accounts,
    'sign-in': summary.needsSignIn.length, sessions: summary.sessions,
    restored: summary.restoredAccounts,
  };
  for (const [key, count] of Object.entries(counts)) {
    $(`config-count-${key}`).textContent = count.toLocaleString(currentLanguage());
  }
  $('config-count-sign-in').parentElement.hidden = encrypted && !counts['sign-in'];
  $('config-count-sessions').parentElement.hidden = $('config-count-restored').parentElement.hidden = !encrypted;
  configError('import');
  $('config-submit-import').textContent = t('config.import.action');
  configImport.showModal();
}

async function chooseConfig() {
  const opener = $('config-open-import');
  const state = $('config-picker-error');
  const message = $('config-picker-message');
  const retry = $('config-pick-retry');
  opener.disabled = true;
  state.hidden = true;
  try {
    const path = await configCall('pick', { save: false, encrypted: false });
    if (!path) return;
    if (!settingsDialog.open) return;
    state.hidden = false;
    message.textContent = t('config.import.loading');
    retry.hidden = true;
    const inspection = await configCall('inspect', { path, password: null });
    state.hidden = true;
    if (!settingsDialog.open) return;
    configSource = { ...inspection, path, filename: path.split(/[\\/]/).at(-1), password: null };
    opener.disabled = false;
    opener.focus();
    if (inspection.summary) { reviewConfig(); return; }
    $('config-unlock-name').textContent = configSource.filename;
    $('config-import-password').value = '';
    $('config-import-password').setAttribute('aria-invalid', 'false');
    $('config-unlock-button').textContent = t('config.unlock');
    configError('unlock');
    configUnlock.showModal();
  } catch (error) {
    message.textContent = String(error);
    state.hidden = retry.hidden = false;
    retry.focus();
  } finally { opener.disabled = false; }
}
$('config-open-import').onclick = $('config-pick-retry').onclick = chooseConfig;

$('config-unlock-form').onsubmit = async (event) => {
  event.preventDefault();
  const input = $('config-import-password');
  const password = input.value;
  configBusy(configUnlock, true);
  input.disabled = true;
  configError('unlock');
  try {
    const inspection = await configCall('inspect', { path: configSource.path, password });
    if (!inspection.encrypted || inspection.fingerprint !== configSource.fingerprint) throw new Error(t('config.changed'));
    Object.assign(configSource, inspection, { password });
    configUnlock.close();
    reviewConfig();
  } catch (error) {
    configError('unlock', error.message ?? String(error));
    input.setAttribute('aria-invalid', 'true');
    $('config-unlock-button').textContent = t('common.retry');
    input.disabled = false;
    input.focus();
    input.select();
  } finally {
    configBusy(configUnlock, false);
    input.disabled = false;
    if (!configUnlock.open) input.value = '';
  }
};

function configSignIns(summary) {
  const accounts = $('config-sign-ins');
  accounts.hidden = !summary.needsSignIn.length;
  accounts.replaceChildren(...summary.needsSignIn.map((entry) => {
    const row = node('li');
    const name = node('span', '', entry.name);
    const button = node('button', 'btn btn--xs', t('account.steps.sign-in'));
    button.type = 'button';
    button.setAttribute('aria-label', `${button.textContent}: ${entry.name}`);
    button.onclick = async () => {
      const account = [...accountState.accounts, ...accountState.others].find((account) => account.id === entry.id) ?? entry;
      if (keyKind(account.kind)) {
        addAccount();
        pickAccountKind('api');
        $('account-name').value = account.id;
        await loadProviders();
        if (accountDialog.open && account.provider) {
          $('account-provider').value = account.provider;
          fillModels();
          $('account-api-model').value = account.model?.replace(`${account.provider}/`, '') ?? '';
        }
        return;
      }
      signInAccount(account, button);
    };
    row.append(icon('user'), name, button);
    return row;
  }));
}

async function reinstallConfigPlugins() {
  if (!configPlugins.length) return;
  $('config-plugin-retry').hidden = true;
  $('config-progress').hidden = false;
  $('config-plugin-progress').removeAttribute('value');
  $('config-plugin-count').textContent = '';
  configError('result');
  configBusy(configResult, true);
  try {
    const failures = await configCall('reinstall', { names: configPlugins });
    if (failures.length) throw new Error(failures.join('\n'));
  } catch (error) {
    configError('result', `${t('config.reinstall.failed')}\n${error.message ?? error}`);
    $('config-plugin-retry').hidden = false;
  } finally {
    $('config-progress').hidden = true;
    configBusy(configResult, false);
  }
}
$('config-plugin-retry').onclick = reinstallConfigPlugins;
window.__TAURI__.event.listen('config:plugin-progress', ({ payload: [{ done, total }] }) => {
  $('config-plugin-progress').max = total;
  $('config-plugin-progress').value = done;
  $('config-plugin-count').textContent = t('config.plugin-count', { done, total });
});

$('config-submit-import').onclick = async () => {
  const { path, password, fingerprint, encrypted } = configSource;
  configBusy(configImport, true);
  configError('import');
  const resumeUi = deck.pauseUiSave();
  let imported;
  try {
    imported = await configCall('import', { path, password, fingerprint });
  } catch (error) {
    configError('import', `${t('config.import.failed')} ${error}`);
    $('config-submit-import').textContent = t('common.retry');
  } finally {
    resumeUi(imported?.ui);
    configBusy(configImport, false);
  }
  if (!imported) return;
  configSource = null;
  configImport.close();
  configReload = Boolean(imported.ui);
  const { summary } = imported;
  $('config-result-note').textContent = summary.needsSignIn.length ? t('config.import.sign-in')
    : encrypted && summary.sessions ? t('config.import.restored') : '';
  configSignIns(summary);
  configPlugins = imported.plugins;
  configError('result');
  $('config-plugin-retry').hidden = true;
  configResult.showModal();
  loadAccounts();
  await reinstallConfigPlugins();
};
$('debug-clear').onclick = () => {
  deck.debugClear();
  debugConsole.replaceChildren();
  showDebugLines([]);
};
const describe = (node) => (node instanceof Element ? `${node.localName}${node.id ? `#${node.id}` : ''}${[...node.classList].map((name) => `.${name}`).join('')}` : '');
// A click names the element that got it and its parents, so a control that ignores clicks shows what covers it.
document.addEventListener('pointerdown', (event) => {
  deck.debugLog('ui', `pointerdown ${event.composedPath().slice(0, 4).map(describe).filter(Boolean).join(' < ')}`);
}, true);
window.addEventListener('error', (event) => deck.debugLog('error', `${event.message} at ${event.filename}:${event.lineno}:${event.colno}`));
window.addEventListener('unhandledrejection', (event) => deck.debugLog('error', `unhandled rejection: ${event.reason?.stack ?? event.reason}`));
for (const button of settingsDialog.querySelectorAll('.step [data-step]')) {
  button.onclick = () => {
    const input = button.closest('.field').querySelector('input');
    if (input.disabled) return;
    if (button.dataset.step === '1') input.stepUp();
    else input.stepDown();
    input.dispatchEvent(new Event('change', { bubbles: true }));
  };
}
$('settings-group-limit').onchange = (event) => {
  const value = Number(event.target.value);
  if (!Number.isInteger(value) || value < 1 || value > 500) {
    event.target.value = groupLimit();
    return;
  }
  localStorage.setItem('groupLimit', value);
  drawnSignature = '';
  if (currentIndex) renderSessions(currentIndex);
};
$('settings-sidebar-days').onchange = (event) => {
  localStorage.setItem('sidebarDays', event.target.value);
  loadSidebar();
};
$('settings-handoff-mode').onchange = (event) => localStorage.setItem('handoffMode', event.target.value);

// Frugal plugin settings. Each one sits in its own Settings section with a Frugal tag, and one cached list feeds every row.
const API_KEYS_BACKUP = 'api_keys_backup';
const NOTICES_GLOBAL = 'notices.global';
const PROTECT_TESTS = 'protect_tests';
const FRUGAL_STYLES = ['ask', 'always', 'never'];
// The rows the Deck draws itself, with what each expects. Without a list (plugin missing or too old) they stay, disabled, with a hint.
const FRUGAL_ROWS = [
  { key: 'projects.root', type: 'path', panel: 'new' },
  { key: 'handoff.tokens', type: 'number', panel: 'handoff', min: 50000, step: 50000 },
  { key: 'commits.style', type: 'choice', panel: 'frugal', options: FRUGAL_STYLES },
  { key: 'humanizer', type: 'choice', panel: 'frugal', options: FRUGAL_STYLES },
  { key: 'heads_up', type: 'bool', panel: 'frugal' },
];
let frugalSettingsData = null;
let frugalSettingsLoading = false;
let frugalSettingsRevision = 0;
let frugalSettingsError = '';
// protect_tests is per project: its value is read in the selected project's folder.
let frugalProject = '';
let frugalProtect = { folder: '', value: undefined };
let frugalProtectRevision = 0;
const frugalSaving = new Set();
const frugalRowErrors = new Map();
const frugalViews = new Map();

function fillSelect(select, options) {
  const button = node('button');
  button.type = 'button';
  button.append(node('selectedcontent'));
  select.replaceChildren(button, ...options.map((opt) => {
    const option = new Option('', opt.value);
    if (opt.hint) {
      const label = node('span', 'opt', opt.label);
      label.append(node('small', '', opt.hint));
      option.append(label);
    } else option.textContent = opt.label;
    return option;
  }));
}

// A Deck locale key, or '' when the Deck has none, so the plugin's own text can take over.
const frugalKnown = (key) => {
  const text = t(key);
  return text === key ? '' : text;
};

function frugalTag(tip) {
  const tag = node('span', 'ftag');
  tag.tabIndex = 0;
  tag.setAttribute('role', 'note');
  tag.setAttribute('aria-label', t(tip));
  tag.dataset.tip = t(tip);
  const mark = icon('logo');
  mark.classList.add('icon--sm');
  tag.append(mark, t('settings.frugal.title'));
  return tag;
}

function frugalState(key, item) {
  const error = frugalRowErrors.get(key) || frugalSettingsError;
  let message = error;
  // Reading the list adds no line: the rows keep their size and show as busy, so nothing moves when the values arrive.
  const loading = !message && !item && frugalSettingsLoading;
  if (!message && !item && !loading) {
    message = t(frugalSettingsData?.reason === 'not-installed'
      ? 'settings.frugal.not-installed'
      : 'settings.frugal.update-required');
  }
  return { message, loading, bad: Boolean(error), retry: Boolean(frugalSettingsError), disabled: !item || frugalSaving.has(key) || Boolean(frugalSettingsError) };
}

function paintFrugalState(panel, state) {
  panel.classList.toggle('row__warn--bad', state.bad);
  panel.querySelector('[role="status"]').classList.toggle('row__hint', !state.bad);
  drawState(panel, state.message, state.retry);
  const row = panel.closest('.row');
  if (!row) return;
  // A row with a tip of its own keeps it.
  if (state.loading) {
    row.setAttribute('aria-busy', 'true');
    if (!row.dataset.tip) {
      row.dataset.tip = t('settings.frugal.loading');
      row.dataset.loadingTip = '';
    }
  } else if (row.hasAttribute('aria-busy')) {
    row.removeAttribute('aria-busy');
    if ('loadingTip' in row.dataset) delete row.dataset.tip;
    delete row.dataset.loadingTip;
  }
}

function retryFrugalSettings() {
  frugalRowErrors.clear();
  loadFrugalSettings();
}

// The line under a row where a failure, loading or a missing plugin shows, as under the API keys row.
function frugalStateLine() {
  const state = node('div', 'row__warn');
  const message = node('span');
  message.setAttribute('role', 'status');
  const retry = node('button', 'btn', t('common.retry'));
  retry.type = 'button';
  retry.hidden = true;
  retry.onclick = retryFrugalSettings;
  state.append(message, retry);
  state.hidden = true;
  return state;
}

function frugalView(key, type, state, draw) {
  frugalViews.set(key, {
    type,
    draw(item) {
      const current = frugalState(key, item);
      draw(item, current);
      paintFrugalState(state, current);
    },
  });
}

function drawFrugalRows() {
  for (const [key, { type, draw }] of frugalViews) draw(frugalItem(frugalSettingsData, key, type));
  drawHandoffAutoHint();
}

// The plugin's own threshold, or its default while the list is missing or not read yet.
function drawHandoffAutoHint() {
  const tokens = frugalItem(frugalSettingsData, 'handoff.tokens', 'number')?.value ?? HANDOFF_AUTO_TOKENS;
  const hint = $('settings-handoff-auto-hint');
  const text = t('settings.handoff.auto.hint', { tokens: compact.format(tokens) });
  if (hint.textContent !== text) hint.textContent = text;
}

function frugalSwitch(id, hintId) {
  const input = node('input', 'switch');
  input.id = id;
  input.type = 'checkbox';
  input.role = 'switch';
  input.disabled = true;
  if (hintId) input.setAttribute('aria-describedby', hintId);
  return input;
}

// The label with its Frugal tag, the hint, the control area and the state line.
function frugalRowShell(key, id, labelled) {
  const { label, help } = itemText({ key }, currentLanguage(), frugalKnown);
  const row = node('div', 'row');
  row.dataset.frugal = key;
  const text = node('div', 'row__text');
  const title = node(labelled ? 'label' : 'span', 'row__label', label);
  if (labelled) title.htmlFor = id;
  title.append(frugalTag('settings.frugal.tip.item'));
  const hint = node('p', 'row__hint', help);
  hint.id = `${id}-hint`;
  text.append(title, hint);
  const ctl = node('div', 'row__ctl');
  const state = frugalStateLine();
  row.append(text, ctl, state);
  return { row, ctl, state, hintId: hint.id };
}

const frugalPanelRows = (panel) => settingsBody.querySelector(`[data-subp="${panel}"] .group__rows`);

function buildFrugalRow(spec) {
  const { key, type } = spec;
  const id = `frugal-setting-${key.replace(/[^a-zA-Z0-9_-]/g, '_')}`;
  const { row, ctl, state, hintId } = frugalRowShell(key, id, type !== 'path');
  const lang = currentLanguage();
  const busy = () => frugalSaving.has(key);
  let draw;
  if (type === 'bool') {
    const input = frugalSwitch(id, hintId);
    input.onchange = () => saveFrugalSetting(key, serializeFrugalValue('bool', input.checked));
    ctl.append(input);
    draw = (item, current) => {
      if (!busy()) input.checked = Boolean(item?.value);
      input.disabled = current.disabled;
    };
  } else if (type === 'choice') {
    const select = node('select');
    select.id = id;
    select.setAttribute('aria-describedby', hintId);
    select.disabled = true;
    select.onchange = () => saveFrugalSetting(key, select.value);
    ctl.append(select);
    let signature;
    draw = (item, current) => {
      const options = (item?.options ?? spec.options).map((option) => optionEntry(option, lang, frugalKnown, key));
      const next = JSON.stringify(options);
      if (next !== signature) {
        signature = next;
        fillSelect(select, options);
      }
      if (!busy()) select.value = String(item?.value ?? options[0]?.value ?? '');
      select.disabled = current.disabled;
    };
  } else if (type === 'number') {
    const field = node('label', 'field field--wide');
    const input = node('input');
    input.id = id;
    input.type = 'number';
    input.min = String(spec.min);
    input.step = String(spec.step);
    input.disabled = true;
    input.setAttribute('aria-describedby', hintId);
    input.onchange = () => {
      const value = Number(input.value);
      // Anything the plugin would refuse goes back to the saved value.
      if (!input.value || !Number.isInteger(value) || value < Number(input.min)) drawFrugalRows();
      else saveFrugalSetting(key, serializeFrugalValue('number', value));
    };
    const step = node('span', 'step');
    const buttons = [['-1', 'minus', 'settings.field.decrease'], ['1', 'plus', 'settings.field.increase']].map(([delta, iconName, i18nKey]) => {
      const btn = node('button');
      btn.type = 'button';
      btn.tabIndex = -1;
      btn.dataset.step = delta;
      btn.disabled = true;
      btn.setAttribute('aria-label', t(i18nKey));
      btn.append(icon(iconName));
      btn.firstChild.classList.add('icon--sm');
      btn.onclick = () => {
        if (input.disabled) return;
        if (delta === '1') input.stepUp();
        else input.stepDown();
        input.dispatchEvent(new Event('change', { bubbles: true }));
      };
      return btn;
    });
    step.append(...buttons);
    field.append(input, step);
    ctl.append(field);
    draw = (item, current) => {
      input.min = String(item?.min ?? spec.min);
      input.step = String(item?.step ?? spec.step);
      if (!busy()) input.value = item?.value ?? spec.min;
      input.disabled = current.disabled;
      for (const btn of buttons) btn.disabled = current.disabled;
    };
  } else {
    const status = node('span', 'status');
    status.setAttribute('aria-live', 'polite');
    const path = node('span', 'path');
    const change = node('button', 'btn', t('settings.frugal.change'));
    change.type = 'button';
    change.disabled = true;
    change.onclick = async () => {
      const picked = await deck.pickFolder();
      if (!picked || !await saveFrugalSetting(key, picked)) return;
      status.textContent = t('common.saved');
      setTimeout(() => { status.textContent = ''; }, 2000);
    };
    ctl.append(status, path, change);
    draw = (item, current) => {
      path.textContent = item?.value ?? '';
      if (item?.value) path.dataset.tip = item.value;
      else delete path.dataset.tip;
      change.disabled = current.disabled;
    };
  }
  frugalView(key, type, state, draw);
  frugalPanelRows(spec.panel).append(row);
}

// Project folders the Deck knows: the chats open now (the active one first), then the chats it has indexed.
function frugalFolders() {
  const open = [...chats.values()].sort((a, b) => (b.id === activeId) - (a.id === activeId)).map((chat) => chat.cwd);
  return projectFolders([...open, ...(currentIndex?.sessions ?? []).map((session) => session.cwd)]);
}

function ensureFrugalProject(folders) {
  if (!folders.includes(frugalProject)) frugalProject = folders[0] ?? '';
}

async function loadFrugalProtect() {
  const folder = frugalProject;
  const revision = ++frugalProtectRevision;
  if (frugalProtect.folder !== folder) frugalProtect = { folder, value: undefined };
  if (!folder || frugalSettingsData?.supported === false) return drawFrugalRows();
  try {
    const item = frugalItem(await deck.frugalSettingsList(folder), PROTECT_TESTS, 'bool');
    if (revision !== frugalProtectRevision) return;
    frugalProtect.value = item?.value;
    frugalRowErrors.delete(PROTECT_TESTS);
  } catch (error) {
    if (revision !== frugalProtectRevision) return;
    frugalProtect.value = undefined;
    frugalRowErrors.set(PROTECT_TESTS, String(error));
  }
  drawFrugalRows();
}

function buildProtectRow() {
  const id = `frugal-setting-${PROTECT_TESTS}`;
  const { row, ctl, state, hintId } = frugalRowShell(PROTECT_TESTS, id, true);
  const select = node('select', 'sel-proj');
  select.setAttribute('aria-label', t('settings.frugal.project'));
  select.disabled = true;
  select.onchange = () => {
    frugalProject = select.value;
    loadFrugalProtect();
  };
  const input = frugalSwitch(id, hintId);
  input.onchange = () => saveFrugalSetting(PROTECT_TESTS, serializeFrugalValue('bool', input.checked), frugalProject);
  ctl.append(select, input);
  let signature;
  frugalView(PROTECT_TESTS, 'bool', state, (item, current) => {
    const folders = frugalFolders();
    ensureFrugalProject(folders);
    const next = folders.join('\n');
    if (next !== signature) {
      signature = next;
      fillSelect(select, folders.map((folder) => ({ value: folder, label: projectName(folder), hint: folder })));
    }
    select.value = frugalProject;
    const known = frugalProtect.folder === frugalProject && typeof frugalProtect.value === 'boolean';
    if (item && frugalProject && !frugalRowErrors.has(PROTECT_TESTS) && frugalProtect.folder !== frugalProject) queueMicrotask(loadFrugalProtect);
    if (!frugalSaving.has(PROTECT_TESTS)) input.checked = known && frugalProtect.value;
    if (item && !current.message) {
      if (!folders.length) current.message = t('settings.frugal.project.none');
      else if (!known) current.loading = true;
    }
    select.disabled = !item || Boolean(frugalSettingsError) || !folders.length;
    input.disabled = current.disabled || !folders.length || !known;
  });
  frugalPanelRows('frugal').append(row);
}

// Providers > Usage already has the API keys row; the Deck's own Sign-in notices row reads and writes notices.global.
function adoptApiKeysBackup() {
  const input = $('settings-api-keys-backup');
  const state = $('settings-api-keys-backup-state');
  input.onchange = () => saveFrugalSetting(API_KEYS_BACKUP, serializeFrugalValue('bool', input.checked));
  state.querySelector('button').onclick = retryFrugalSettings;
  frugalView(API_KEYS_BACKUP, 'bool', state, (item, current) => {
    if (!frugalSaving.has(API_KEYS_BACKUP)) input.checked = item?.value ?? false;
    input.disabled = current.disabled;
  });
}

function adoptSignInNotices() {
  const input = $('settings-topbar-notices');
  const state = frugalStateLine();
  input.labels[0].append(frugalTag('settings.frugal.tip.item'));
  input.closest('.row').append(state);
  input.onchange = () => saveFrugalSetting(NOTICES_GLOBAL, serializeFrugalValue('bool', input.checked));
  frugalView(NOTICES_GLOBAL, 'bool', state, (item, current) => {
    if (!frugalSaving.has(NOTICES_GLOBAL)) input.checked = item ? item.value : topBarOn('notices');
    input.disabled = current.disabled;
  });
}

// The top bar's sign-in button follows the plugin's value, kept where the Deck reads it before the list loads.
function syncNoticesMirror() {
  const item = frugalItem(frugalSettingsData, NOTICES_GLOBAL, 'bool');
  if (!item || localStorage.getItem('topBar.notices') === String(item.value)) return;
  localStorage.setItem('topBar.notices', item.value);
  drawTopBar();
}

async function loadFrugalSettings() {
  const revision = ++frugalSettingsRevision;
  frugalSettingsLoading = true;
  frugalSettingsError = '';
  drawFrugalRows();
  try {
    const data = await deck.frugalSettingsList();
    if (revision !== frugalSettingsRevision) return;
    frugalSettingsData = data;
    syncNoticesMirror();
  } catch (error) {
    if (revision !== frugalSettingsRevision) return;
    frugalSettingsError = String(error);
  }
  frugalSettingsLoading = false;
  drawFrugalRows();
  if (!frugalSettingsError) loadFrugalProtect();
}

// Saves one setting (protect_tests in its project's folder). A failure leaves the cached value, so the control goes back, and shows under the row.
async function saveFrugalSetting(key, value, folder = null) {
  if (frugalSaving.has(key)) return false;
  frugalRowErrors.delete(key);
  frugalSaving.add(key);
  drawFrugalRows();
  let saved = false;
  try {
    await deck.frugalSettingsSet(key, value, folder);
    saved = true;
    if (key === PROTECT_TESTS) {
      if (folder === frugalProtect.folder) frugalProtect.value = value === 'true';
    } else {
      const item = deckFrugalItems(frugalSettingsData).find((each) => each.key === key);
      if (item) item.value = parseFrugalValue(item.type, value);
    }
  } catch (error) {
    frugalRowErrors.set(key, String(error));
  }
  frugalSaving.delete(key);
  syncNoticesMirror();
  await loadFrugalSettings();
  return saved;
}

for (const spec of FRUGAL_ROWS) buildFrugalRow(spec);
drawHandoffAutoHint();
buildProtectRow();
adoptApiKeysBackup();
adoptSignInNotices();
$('perf-mode-label').append(t('settings.frugal.item.performance.mode.label'), frugalTag('settings.frugal.tip.item'));
$('settings-head-tag').append(frugalTag('settings.frugal.tip.group'));

function syncHandoffDelay() {
  for (const control of $('settings-handoff-delay').closest('.field').querySelectorAll('input, button')) {
    control.disabled = !handoffAuto();
  }
}
$('settings-handoff-auto').onchange = (event) => {
  localStorage.setItem('handoffAuto', event.target.checked);
  syncHandoffDelay();
};
$('settings-handoff-delay').onchange = (event) => {
  const value = Number(event.target.value);
  if (event.target.value === '' || !Number.isInteger(value) || value < 0 || value > 600) {
    event.target.value = handoffDelay();
    return;
  }
  localStorage.setItem('handoffDelay', value);
};
$('settings-handoff-note').onchange = (event) => {
  localStorage.setItem('handoffNote', event.target.checked);
  drawHandoff();
};
$('settings-confirm-close').onchange = (event) => setConfirmsClose(event.target.checked);
$('settings-bypass').onchange = async (event) => {
  if (event.target.checked) {
    event.target.checked = false; // Stays off until the warning is accepted.
    if (!await askBypass()) return;
    event.target.checked = true;
  }
  setBypass(event.target.checked);
  if (!event.target.checked) localStorage.removeItem(BOTH_ACCEPTED);
  for (const chat of chats.values()) drawChat(chat);
};
// A folder ({ folder }), or a sidebar group or workspace ({ group | workspace, folder }) whose servers go off on top of each chat's folder.
// Only connected servers and the ones turned off are listed; the rest wait in the Add menu.
let mcpScope = null;
let mcpShown = null;
// Saves queue on one promise, so quick toggles land in order.
let mcpSaving = Promise.resolve();
// `claude mcp list` health-checks every server, so a list stays cached and shows at once; a fresh one replaces it while untouched.
const mcpCache = new Map();
const mcpKey = (scope) => JSON.stringify([scope.global, scope.folder, scope.group, scope.workspace]);
// From Claude Code's MCP docs and `claude mcp add --help` (2026-11-15). A server whose name already appears is left out.
const MCP_RECOMMENDED = [
  { name: 'notion', transport: 'http', target: 'https://mcp.notion.com/mcp' },
  { name: 'linear', transport: 'http', target: 'https://mcp.linear.app/mcp' },
  { name: 'sentry', transport: 'http', target: 'https://mcp.sentry.dev/mcp' },
  { name: 'asana', transport: 'sse', target: 'https://mcp.asana.com/sse' },
];

// The last good listing of each scope stays after the 30 s cache lapses or a change clears it: it shows at once and a fresh one replaces it.
// The global one also survives a restart.
const mcpLast = new Map();
const MCP_STORED = 'mcpGlobalList';

function fetchMcp(scope, maxAge) {
  const key = mcpKey(scope);
  const known = mcpCache.get(key);
  if (known && Date.now() - known.at < maxAge) return known.pending;
  const pending = deck.mcpList(scope).catch((error) => ({ error: String(error) }));
  mcpCache.set(key, { pending, at: Date.now() });
  pending.then((result) => {
    if (result?.error) {
      if (mcpCache.get(key)?.pending === pending) mcpCache.delete(key);
      return;
    }
    mcpRemember(scope, result);
  });
  return pending;
}

function mcpRemember(scope, result) {
  mcpLast.set(mcpKey(scope), result);
  if (!scope.global) return;
  try { localStorage.setItem(MCP_STORED, JSON.stringify(result)); } catch { /* the stored copy is only a head start */ }
}

function mcpKnown(scope) {
  const last = mcpLast.get(mcpKey(scope));
  if (last || !scope.global) return last ?? null;
  try {
    const stored = JSON.parse(localStorage.getItem(MCP_STORED));
    return Array.isArray(stored?.servers) ? stored : null;
  } catch { return null; }
}

// "√ Connected" or "✗ Failed to connect - ECONNREFUSED…": the words without the mark, and their first part.
// Connected only when every account that has it connects; otherwise the first failing account's status, and where it fails.
function serverHealth({ status, statuses = {} }) {
  const failing = Object.entries(statuses).filter(([, each]) => !/^connected$/i.test(mcpStatus(each).short));
  const { full, short } = mcpStatus(failing[0]?.[1] ?? status);
  const connected = /^connected$/i.test(short);
  const auth = !connected && /auth/i.test(full);
  return { full, short, failingAccounts: failing.map(([account]) => account), connected, auth, tone: connected ? 'ok' : auth ? 'warn' : 'bad' };
}

function mcpStatus(status) {
  const full = status.replace(/^[^\p{L}]+/u, '');
  return { full, short: full.split(/ [—-] |: /)[0] };
}

// Checked means on in the chats this dialog applies to.
// A server's name as rows show it: without the plugin: or claude.ai prefix, which the row names as its source.
const mcpLabel = (name) => name.replace(/^plugin:[^:]+:/, '').replace(/^claude\.ai /, '');
const mcpSource = (name) => name.match(/^plugin:([^:]+):/)?.[1] ?? (/^claude\.ai /.test(name) ? 'claude.ai' : '');

function mcpEntry(name, badge, full = name) {
  const item = node('div', 'ent ent--plain');
  const text = node('div', 'ent__text');
  const title = node('span', 'ent__name');
  const label = node('span', '', name);
  if (full !== name) label.dataset.tip = full;
  title.append(label);
  if (badge) title.append(node('span', 'badge badge--muted', badge));
  const sub = node('span', 'ent__sub');
  const controls = node('div', 'ent__ctl');
  text.append(title, sub);
  item.append(text, controls);
  return { item, sub, controls };
}

function mcpRow(row) {
  const name = mcpLabel(row.name);
  const { item, sub, controls } = mcpEntry(name, row.badge, row.name);
  const input = node('input', 'switch');
  input.type = 'checkbox';
  input.setAttribute('role', 'switch');
  input.setAttribute('aria-label', name);
  input.checked = row.checked;
  input.dataset.name = row.name;
  if (row.deck) input.dataset.deck = '1';
  const frugal = row.name.startsWith('plugin:frugal:');
  const status = row.status ? node('span', '', row.status) : null;
  if (status) {
    status.dataset.tip = row.title ?? row.status;
    sub.append(status);
  }
  if (frugal) sub.append(`· ${t('mcp.frugal.about')}`);
  else if (row.note) sub.append(`· ${row.note}`);
  if (row.path) {
    const path = node('span', 'path', row.path);
    path.dataset.tip = row.path;
    sub.append('·', path);
  }
  let signIn = null;
  if (row.signIn) {
    signIn = node('button', row.signInAccent ? 'btn btn--accent' : 'btn', row.signIn);
    signIn.type = 'button';
    signIn.dataset.tip = row.signInOn.length ? t('mcp.sign-in.accounts-tip', { accounts: row.signInOn.join(', ') }) : t('mcp.sign-in.shared-tip');
    signIn.onclick = () => openMcpLogin(row);
    controls.append(signIn);
  }
  let access = null;
  if (row.access) {
    const state = access = accessState(row);
    mcpAccess.set(row.name, state);
    const label = t('mcp.access.title', { name });
    state.select = mcpScope.global ? mcpSegment(state, input, label) : accessSelect(state, label);
    state.button = state.select;
    controls.append(state.select);
    // The delegate kinds and the move to the Deck have no room in the row; this opens them.
    if (mcpScope.global || state.kinds || row.import || row.everywhere) {
      const more = node('button', 'btn btn--icon btn--ghost');
      more.type = 'button';
      more.setAttribute('aria-haspopup', 'dialog');
      more.setAttribute('aria-label', t('mcp.access.kinds-tip'));
      more.dataset.tip = row.delegable ? t('mcp.access.kinds-tip') : t('mcp.access.chat-tip');
      more.append(icon('settings'));
      more.onclick = () => openAccess(state);
      state.button = more;
      controls.append(more);
    }
  }
  // Frugal's own servers are always on: the Deck delegates through them.
  if (frugal) {
    input.checked = input.disabled = input.hidden = true;
    item.dataset.tip = t('mcp.frugal.always-tip');
    const locked = node('span', 'status lockd');
    locked.innerHTML = '<svg class="icon icon--sm" aria-hidden="true"><use href="#i-lock"/></svg>';
    locked.append(t('mcp.frugal.always'));
    controls.append(locked);
  }
  controls.append(input);
  if (mcpScope.global && !frugal && row.name.startsWith('plugin:')) {
    const button = node('button', 'btn btn--ghost', t('mcp.plugin.view'));
    button.type = 'button';
    button.onclick = () => {
      pluginJump = row.source;
      openExtensions('plugins');
    };
    controls.append(button);
  }
  if (row.removable) {
    const button = node('button', 'btn btn--icon btn--ghost');
    button.type = 'button';
    button.append(icon('trash'));
    button.setAttribute('aria-label', t('prompt.remove-file', { name }));
    button.dataset.tip = row.deck
      ? t('mcp.remove.deck-tip')
      : t('mcp.remove.accounts-tip', { accounts: row.accounts.join(', ') });
    button.onclick = () => removeMcp(row, button);
    controls.append(button);
  }
  // An off server waits: its access is disabled, and a Deck server says Off and hides Sign in. A toggle or a reverted save ('input') syncs it.
  const sync = () => {
    if (access) {
      if (mcpScope.global) drawAccessButton(access);
      else access.select.disabled = !input.checked;
    }
    if (!row.deck) return;
    if (signIn) signIn.hidden = !input.checked;
    if (!status) return;
    const tone = input.checked ? row.tone : 'off';
    status.className = tone ? `dot dot--${tone}` : 'dot';
    status.textContent = input.checked ? row.status : t('mcp.status.off');
  };
  if (status) status.className = row.tone ? `dot dot--${row.tone}` : 'dot';
  input.addEventListener('input', sync);
  sync();
  return item;
}

const MCP_KINDS = { claude: 'Claude', codex: 'Codex', grok: 'Grok', opencode: 'OpenCode' };
const MCP_MODES = { checked: t('mcp.access.label'), auto: t('mcp.access.auto.label'), delegates: t('mcp.access.delegates.label') };
// Per server: the accounts whose chats load it, its chat mode and the delegate kinds that may use it. The Access dialog edits and saves it.
const mcpAccess = new Map();

function accessState(row) {
  const ids = row.deck ? accountState.accounts.map((account) => account.id) : row.accountIds ?? [];
  const mode = (mcpShown.delegateOnly ?? []).includes(row.name) ? 'delegates' : (mcpShown.auto ?? []).includes(row.name) ? 'auto' : 'checked';
  const kinds = row.delegable ? ((mcpShown.noDelegate ?? []).includes(row.name) ? [] : mcpShown.kinds?.[row.name] ?? Object.keys(MCP_KINDS)) : null;
  return { row, ids, off: new Set((mcpShown.accountsOff?.[row.name] ?? []).filter((id) => ids.includes(id))), mode, kinds, button: null };
}

// The select shows the mode; changing it saves at once, and a failed save puts the previous choice back.
function accessSelect(state, label) {
  const select = document.createElement('select');
  select.setAttribute('aria-label', label);
  const shown = document.createElement('button');
  shown.append(document.createElement('selectedcontent'));
  select.append(shown);
  for (const mode of ['checked', 'auto', 'delegates']) {
    const option = new Option('', mode);
    const body = node('span', 'opt', t(`mcp.access.${mode}.label`));
    body.append(node('small', '', t(`mcp.access.${mode}.hint`)));
    option.append(body);
    select.append(option);
  }
  select.value = state.mode;
  select.onchange = () => {
    const previous = state.mode;
    const next = select.value;
    state.mode = next;
    saveMcp('mcp-error', () => {
      if (state.mode !== next) return;
      state.mode = select.value = previous;
    });
  };
  return select;
}

function extensionSegment(name, label, choices, selected) {
  const group = node('div', 'seg seg--on');
  group.setAttribute('role', 'radiogroup');
  group.setAttribute('aria-label', label);
  for (const [value, key] of choices) {
    const choice = node('label');
    choice.dataset.s = value === 'checked' ? 'on' : value;
    const radio = node('input');
    radio.type = 'radio';
    radio.name = name;
    radio.value = value;
    radio.checked = value === selected;
    choice.append(radio, t(key));
    group.append(choice);
  }
  return group;
}

const EXT_ACTIVE = ['on', 'plugins.state.on'];
const EXT_OFF = ['off', 'settings.voice.input.off'];

function mcpSegment(state, enabled, label) {
  const group = extensionSegment(`mcp-mode-${state.row.name}`, label,
    [['checked', EXT_ACTIVE[1]], ['delegates', 'mcp.access.delegates.label'], EXT_OFF]);
  enabled.hidden = true;
  group.onchange = ({ target }) => {
    const previous = { mode: state.mode, checked: enabled.checked };
    const next = { mode: target.value === 'off' ? state.mode : target.value, checked: target.value !== 'off' };
    state.mode = next.mode;
    enabled.checked = next.checked;
    enabled.dispatchEvent(new Event('input'));
    saveMcp('mcp-error', () => {
      if (state.mode !== next.mode || enabled.checked !== next.checked) return;
      state.mode = previous.mode;
      enabled.checked = previous.checked;
      enabled.dispatchEvent(new Event('input'));
    });
  };
  state.enabled = enabled;
  return group;
}

function drawAccessButton(state) {
  if (!state.enabled) {
    state.select.value = state.mode;
    return;
  }
  const mode = state.mode === 'delegates' ? 'delegates' : 'checked';
  const value = state.enabled.checked ? mode : 'off';
  state.select.querySelector(`[value="${value}"]`).checked = true;
  // Auto remains editable from the access dialog and is shown on the selected option.
  state.select.querySelector('[value="checked"]').parentElement.lastChild.textContent = t(state.mode === 'auto' ? 'mcp.access.auto.label' : 'plugins.state.on');
}

function openAccess(state) {
  const { row } = state;
  const dialog = $('mcp-access-dialog');
  $('mcp-access-title').textContent = t('mcp.access.title', { name: row.name });
  const box = (text, checked, value) => {
    const label = node('label', 'organize__check');
    const input = document.createElement('input');
    input.type = 'checkbox';
    input.checked = checked;
    input.value = value;
    label.append(input, text);
    return label;
  };
  const kinds = $('mcp-access-kinds');
  kinds.hidden = !state.kinds;
  kinds.querySelector('.access__list').replaceChildren(...Object.entries(MCP_KINDS).map(([kind, label]) => box(label, Boolean(state.kinds?.includes(kind)), kind)));
  const sync = () => {
    for (const radio of dialog.querySelectorAll('[name="mcp-access-mode"]')) radio.checked = radio.value === state.mode;
    for (const input of kinds.querySelectorAll('input')) input.checked = Boolean(state.kinds?.includes(input.value));
  };
  sync();
  // Moving a server to the Deck lets every account and delegate run it.
  const move = $('mcp-access-move');
  move.replaceChildren();
  if (row.import || row.everywhere) {
    const button = node('button', 'btn', row.import ? t('mcp.add.submit.label') : t('mcp.access.use-everywhere'));
    button.type = 'button';
    button.onclick = () => {
      dialog.close();
      if (row.import) showMcpForm(row.import);
      else useEverywhere(row, state.button);
    };
    move.append(node('span', 'access__legend', t('mcp.access.every-account')), node('p', 'settings__hint', row.import
      ? t('mcp.access.import-hint', { accounts: row.accounts.join(', ') })
      : t('mcp.access.move-hint', { target: row.everywhere.target })), button);
  }
  showStatus('mcp-access-status', '');
  // Each change saves at once; a failed save puts the previous choice back.
  const onchange = dialog.onchange = () => {
    const previous = { mode: state.mode, kinds: state.kinds };
    state.mode = dialog.querySelector('[name="mcp-access-mode"]:checked')?.value ?? 'checked';
    if (state.kinds) state.kinds = [...kinds.querySelectorAll('input:checked')].map((input) => input.value);
    const next = { mode: state.mode, kinds: state.kinds };
    drawAccessButton(state);
    saveMcp('mcp-access-status', () => {
      if (state.mode !== next.mode || state.kinds !== next.kinds) return;
      Object.assign(state, previous);
      drawAccessButton(state);
      if (dialog.open && dialog.onchange === onchange) sync();
    });
  };
  dialog.showModal();
}

// A claude.ai connector lives in one Claude account; its URL as a Deck server reaches every account and delegate, and replaces the connector in chats.
async function useEverywhere(row, button) {
  button.disabled = true;
  const { name, transport, target } = row.everywhere;
  const message = $('mcp-error');
  message.hidden = false;
  const added = await deck.mcpAdd({ name, transport, target }).catch((error) => ({ error: String(error) }));
  // On everywhere the connector was on; chats deny the connector by name while its copy loads.
  const global = mcpShown.global ?? [];
  const result = added?.error || !global.includes(row.name) ? added : await deck.mcpSet({ global: true }, [], [...global, name]).catch((error) => ({ error: String(error) }));
  if (result?.error) {
    message.textContent = result.error;
    button.disabled = false;
    return;
  }
  message.textContent = t('mcp.access.moved', { previous: row.name, name });
  refreshMcp();
}

// Unlike its checkbox, which applies to this folder, group or workspace, removing reaches every folder and delegated work.
async function removeMcp(row, button) {
  const text = row.deck ? t('mcp.remove.deck-text') : t('mcp.remove.account-text', { accounts: row.accounts.join(', ') });
  if (!await askConfirm(t('organize.remove.title', { name: row.name }), text, t('common.remove'), true)) return;
  button.disabled = true;
  const result = await deck.mcpRemove(row.name, Boolean(row.deck), mcpScope).catch((error) => ({ error: String(error) }));
  const message = $('mcp-error');
  message.hidden = false;
  if (result?.error) {
    message.textContent = result.error;
    button.disabled = false;
    return;
  }
  message.textContent = t('mcp.remove.done', { name: row.name });
  button.closest('.ent').remove();
  mcpAccess.delete(row.name);
  refreshMcp();
}

// After a change outside the checkboxes: a fresh list once queued saves land, drawn unless another save started meanwhile.
function refreshMcp() {
  mcpCache.clear();
  const scope = mcpScope;
  const saving = mcpSaving;
  if (scope && mcpOpen()) saving.then(() => fetchMcp(scope, 0)).then((result) => { if (mcpScope === scope && mcpSaving === saving && mcpOpen()) drawMcp(result); });
}

// A Deck server signs in through the store by default. Account servers use the account that provides them.
let mcpLogin = null;

function openMcpLogin(row, folder = null, done = null) {
  const accounts = accountState.accounts.filter((account) => account.signedIn);
  const fallback = accounts.find((account) => account.id === chats.get(activeId)?.account) ?? accounts[0];
  const select = $('mcp-login-account');
  select.replaceChildren(...accounts.map((account) => new Option(account.name, account.id)));
  if (row.deck) select.prepend(new Option(t('mcp-login.all-accounts'), ':store'));
  select.value = row.deck ? ':store' : (accounts.find((account) => row.signInOn.includes(account.name)) ?? fallback)?.id ?? '';
  $('mcp-login-title').textContent = t('account.sign-in.folder', { name: row.name });
  $('mcp-login').showModal();
  mcpLogin = { row, folder, done };
  startMcpLogin();
}

async function startMcpLogin() {
  const { row, folder: chatFolder, done } = mcpLogin;
  stopMcpLogin();
  const term = new Terminal(termOptions());
  const fit = new FitAddon();
  term.loadAddon(fit);
  $('mcp-login-term').replaceChildren();
  term.open($('mcp-login-term'));
  fit.fit();
  const id = crypto.randomUUID();
  mcpLogin = { id, row, term, folder: chatFolder, done };
  term.onData((data) => deck.input(id, data));
  term.focus();
  const account = $('mcp-login-account').value;
  if (!account) return term.write(t('mcp-login.no-account'));
  // The home folder asks for trust on every run, so a global sign-in runs in the default chat folder.
  const folder = chatFolder ?? (mcpScope?.global ? await deck.defaultFolder().catch(() => null) : mcpScope?.folder ?? null);
  if (mcpLogin?.id !== id) return;
  const result = await deck.mcpLogin({ id, cols: term.cols, rows: term.rows, accountId: account === ':store' ? 'store' : account, useAccount: account === 'store', folder, deckServer: row.deck ? row.name : null })
    .catch((error) => ({ error: String(error) }));
  if (result?.error && mcpLogin?.id === id) term.write(result.error);
}

function stopMcpLogin() {
  if (!mcpLogin?.id) return;
  deck.kill(mcpLogin.id);
  mcpLogin.term.dispose();
  mcpLogin.id = null;
}

function closeMcpLogin() {
  stopMcpLogin();
  const done = mcpLogin?.done;
  mcpLogin = null;
  $('mcp-login').close();
  refreshMcp();
  done?.();
}

deck.onData((id, data) => { if (mcpLogin?.id === id) mcpLogin.term.write(data); });
// Leaving Claude Code closes the window; a failed start stays open to show why.
deck.onExit((id, code) => { if (mcpLogin?.id === id && code === 0) closeMcpLogin(); });
$('mcp-login-account').onchange = startMcpLogin;
$('mcp-login-close').onclick = closeMcpLogin;

// A server the backup holds that is gone from its account, folder or the Deck. Restore puts its saved config back; Delete erases it for good.
function removedRow(entry) {
  const { item: row, sub, controls } = mcpEntry(mcpLabel(entry.name), undefined, entry.name);
  const where = entry.folder ? t('mcp.removed.location', { account: entry.account, folder: entry.folder }) : entry.account;
  const status = node('span', '', where);
  status.dataset.tip = t('mcp.removed.location-tip', { target: entry.target, where });
  sub.append(status);
  const message = (text, failed = false) => {
    $('mcp-error').hidden = false;
    showStatus('mcp-error', text, failed);
  };
  const restore = node('button', 'btn', t('common.restore'));
  restore.type = 'button';
  restore.dataset.tip = t('mcp.removed.hint');
  const forget = node('button', 'btn btn--icon btn--ghost');
  forget.type = 'button';
  forget.append(icon('trash'));
  forget.dataset.i18nTip = 'mcp.delete.permanent';
  forget.dataset.tip = t(forget.dataset.i18nTip);
  forget.setAttribute('aria-label', t('extensions.action', { action: forget.dataset.tip, name: entry.name }));
  // The listing kept for the next visit drops the entry too.
  const gone = (restored) => {
    mcpCache.clear();
    if (mcpShown?.removed) mcpShown.removed = mcpShown.removed.filter(({ owner, place, name }) => owner !== entry.owner || place !== entry.place || name !== entry.name);
    if (mcpShown && !restored) mcpRemember(mcpScope, mcpShown);
    row.remove();
    const count = $('mcp-removed').children.length;
    mcpEmpty.removed = !count;
    $('mcp-tab-removed').hidden = !count;
    $('mcp-tab-removed').querySelector('.settings__count').textContent = count;
    showMcpSection(mcpPanel);
  };
  restore.onclick = async () => {
    restore.disabled = forget.disabled = true;
    const result = await deck.mcpRestore(entry.owner, entry.place, entry.name).catch((error) => ({ error: String(error) }));
    if (result?.error) {
      message(result.error, true);
      restore.disabled = forget.disabled = false;
      return;
    }
    message(t('mcp.removed.restored', { name: entry.name, where }));
    gone(true);
    refreshMcp();
  };
  forget.onclick = async () => {
    if (!await askConfirm(t('mcp.delete.title', { name: entry.name }), t('mcp.delete.text'), t('mcp.delete.permanent'), true)) return;
    restore.disabled = forget.disabled = true;
    const result = await deck.mcpDelete(entry.owner, entry.place, entry.name).catch((error) => ({ error: String(error) }));
    if (result?.error) {
      message(result.error, true);
      restore.disabled = forget.disabled = false;
      return;
    }
    message(t('mcp.delete.done', { name: entry.name }));
    gone();
  };
  controls.append(restore, forget);
  return row;
}

function mcpGroup(title, rows, empty = '') {
  const group = node('div', 'group');
  const list = node('div', 'group__rows');
  list.append(...(rows.length ? rows.map(mcpRow) : [node('p', 'mcp__empty', empty)]));
  group.append(node('h3', 'group__title', title), list);
  return group;
}

// `claude mcp list` never sees Deck servers: they reach chats through --mcp-config, so only /mcp checks or signs them in.
// Signed in: the store or an account holds a live token. Needs sign-in: /mcp or a chat was asked to sign in and no token came since.
function deckRow(name, config, checked, signedIn, needsAuth) {
  const remote = config.type !== 'stdio';
  const badge = { stdio: 'stdio', sse: 'SSE' }[config.type] ?? 'HTTP';
  const path = config.url ?? [config.command, ...(config.args ?? [])].filter(Boolean).join(' ');
  const tone = remote && needsAuth ? 'warn' : remote && signedIn ? 'ok' : null;
  return { name, deck: true, checked, badge, path, tone, status: remote ? (needsAuth ? t('mcp.status.needs-sign-in') : signedIn ? t('mcp.status.signed-in') : t('mcp.status.checked')) : t('mcp.status.local'), title: remote ? config.url : undefined,
    signIn: remote && !signedIn ? t('mcp.sign-in.once') : null, signInAccent: true, signInOn: [], removable: true, access: !name.startsWith('plugin:frugal:'), delegable: true };
}

function drawMcp(result) {
  const list = $('mcp-list');
  if (result?.error) {
    list.replaceChildren(emptyState(result.error, () => {
      list.replaceChildren(loadingState());
      refreshMcp();
    }));
    return;
  }
  mcpShown = result;
  mcpAccess.clear();
  const global = new Set(result.global ?? []);
  const off = new Set(result.off ?? []);
  const on = new Set(result.on ?? []);
  const checked = (name) => (mcpScope?.global ? global.has(name) : (global.has(name) || on.has(name)) && !off.has(name));
  const deckServers = Object.entries(result.deck ?? {});
  // A server imported into the Deck shows once, as the Deck's: same name, same on and off, and it runs on any account.
  // A claude.ai connector moved to the Deck shows only as its Deck copy, and comes back when that copy is removed.
  const deckUrls = new Set(deckServers.map(([, config]) => config.url).filter(Boolean));
  const moved = (result.servers ?? []).filter(({ name, target }) => /^claude\.ai /.test(name) && deckUrls.has(target)).map(({ name }) => name);
  const rows = (result.servers ?? []).filter(({ name }) => !result.deck?.[name] && !moved.includes(name)).map(({ name, status, target, transport, accounts, accountIds, statuses = {} }) => {
    const { full, short, failingAccounts, connected, auth, tone } = serverHealth({ status, statuses });
    const withAccounts = (status) => failingAccounts.length && failingAccounts.length < accounts.length
      ? t('mcp.status.in-accounts', { status, accounts: failingAccounts.join(', ') }) : status;
    // A plain account server missing from some account can become a Deck server; claude.ai connectors and plugin servers cannot.
    const own = !/^(claude\.ai |plugin:)/.test(name) && /^[A-Za-z0-9][\w-]{0,63}$/.test(name);
    const portable = own && accounts.length < result.accounts;
    const copy = name.replace(/^claude\.ai /, '').toLowerCase().replace(/[^a-z0-9_-]+/g, '-').replace(/^[-_]+|-+$/g, '').slice(0, 64);
    const everywhere = /^claude\.ai /.test(name) && /^https?:\/\/\S+$/.test(target) && copy && !result.deck?.[copy] && accounts.length < result.accounts
      ? { name: copy, transport, target } : null;
    return { name, accounts, tone, status: withAccounts(short), title: t('mcp.status.details', { status: withAccounts(full), target, accounts: accounts.join(', ') }), checked: checked(name),
      connected, auth, source: mcpSource(name), removable: own, access: !name.startsWith('plugin:frugal:'), delegable: own, accountIds, everywhere, import: portable ? { name, transport, target } : null, signIn: connected ? null : /auth/i.test(full) ? t('account.steps.sign-in') : t('mcp.reconnect'), signInAccent: /auth/i.test(full),
      signInOn: failingAccounts.length ? failingAccounts : accounts };
  });
  const listed = new Set([...rows.map((row) => row.name), ...deckServers.map(([name]) => name), ...moved]);
  const gone = new Set((result.removed ?? []).map((entry) => entry.name));
  for (const name of new Set([...global, ...on, ...off])) if (!listed.has(name) && !gone.has(name)) rows.push({ name, status: t('mcp.status.not-listed'), checked: checked(name), connected: true, access: !name.startsWith('plugin:frugal:') });
  const fromPlugin = (row) => row.name.startsWith('plugin:');
  if (mcpScope.global) {
    const count = settingsTab('extensions', 'mcp').querySelector('.n');
    count.textContent = rows.length + deckServers.length;
    count.hidden = false;
  }
  // Plugin servers, account servers, then Deck servers available to every account.
  // One waiting for a sign-in stays in its account's group with its Sign in button; only failures go to Not connected.
  const owners = new Map();
  for (const row of rows.filter((each) => (each.connected || each.auth) && !fromPlugin(each))) {
    const owner = row.accounts?.[0] ?? '';
    row.note = [row.source, row.accounts?.length > 1 ? t('mcp.also-in', { accounts: row.accounts.slice(1).join(', ') }) : ''].filter(Boolean).join(' · ');
    owners.set(owner, [...(owners.get(owner) ?? []), row]);
  }
  const deckGroup = mcpGroup(t('mcp.group.deck'), deckServers.map(([name, config]) => deckRow(name, config, checked(name), (result.signedIn ?? []).includes(name), (result.needsAuth ?? []).includes(name))), t('mcp.deck-servers.none'));
  deckGroup.id = 'mcp-deck';
  list.replaceChildren(
    ...(rows.some(fromPlugin) ? [mcpGroup(t('mcp.group.plugins'), rows.filter(fromPlugin))] : []),
    ...[...owners].map(([owner, group]) => mcpGroup(owner ? t('mcp.group.account', { name: owner }) : t('mcp.account-servers.title'), group)),
    deckGroup,
  );
  // Not connected and Removed are their own tabs; the folder dialog shows its tab only when it holds something.
  const failing = rows.filter((row) => !row.connected && !row.auth && !fromPlugin(row));
  const removed = result.removed ?? [];
  const fill = (id, entries, empty) => $(id).replaceChildren(...(entries.length ? entries : [node('p', 'mcp__empty', empty)]));
  fill('mcp-failing', failing.map(mcpRow), t('mcp.failing.empty'));
  fill('mcp-removed', removed.map(removedRow), t('mcp.removed.empty'));
  mcpEmpty.failing = !failing.length;
  mcpEmpty.removed = !removed.length;
  for (const [tab, count] of [['mcp-tab-failing', failing.length], ['mcp-tab-removed', removed.length]]) {
    $(tab).hidden = !count;
    $(tab).querySelector('.settings__count').textContent = count;
  }
  $('mcp-new-add').disabled = false;
  showMcpSection(mcpPanel);
  const names = [...rows.map((row) => row.name), ...deckServers.map(([name]) => name)].map((name) => name.toLowerCase());
  drawMcpSuggestions(MCP_RECOMMENDED.filter((server) => !names.some((name) => name.includes(server.name))));
}

function drawMcpSuggestions(servers) {
  const chip = (label, onclick) => {
    const button = node('button', '', label);
    button.type = 'button';
    button.onclick = onclick;
    return button;
  };
  $('mcp-suggest').replaceChildren(...servers.map((server) => {
    const button = chip(server.name, () => showMcpForm(server));
    button.dataset.tip = server.target;
    button.dataset.name = server.name;
    return button;
  }));
  $('mcp-add-section').hidden = !servers.length;
}

// Global servers show in Settings > Extensions, the panels stacked as groups; a folder borrows the same panels in its own dialog, one at a time.
const mcpBody = $('mcp-body');
const mcpFooter = $('mcp-dialog').querySelector('.settings__footer');
const mcpOpen = () => (mcpScope?.global ? settingsDialog : $('mcp-dialog')).open;
let mcpPanel = 'servers';
const mcpEmpty = { failing: true, removed: true };
// Settings shows the server groups and add form together.
function showMcpSection(name) {
  const global = Boolean(mcpScope?.global);
  mcpPanel = global || mcpEmpty[name] ? 'servers' : name;
  for (const panel of mcpBody.children) panel.hidden = global ? Boolean(mcpEmpty[panel.dataset.panel]) : panel.dataset.panel !== mcpPanel;
  for (const tab of $('mcp-dialog').querySelectorAll('.settings__tab')) {
    if (tab.dataset.section === mcpPanel) tab.setAttribute('aria-current', 'page');
    else tab.removeAttribute('aria-current');
  }
}
async function openMcpDialog(scope) {
  await mcpSaving; // Queued saves read the rows shown now.
  mcpScope = scope;
  mcpShown = null;

  $('mcp-folder').textContent = $('mcp-folder').dataset.tip = scope.global ? t('mcp.scope.all') : scope.workspace ?? groupLabel(scope.group) ?? scope.folder;
  (scope.global ? $('settings-mcp') : $('mcp-dialog').querySelector('.settings__pane')).append(mcpBody, mcpFooter);
  mcpAccess.clear();
  showMcpSection('servers');
  const signIn = t('mcp.scope.sign-in');
  $('mcp-note').textContent = scope.global
    ? t('mcp.scope.global-note', { signIn })
    : scope.workspace ? t('mcp.scope.workspace-note', { signIn })
    : scope.group ? t('mcp.scope.group-note', { signIn })
    : t('mcp.scope.folder-note', { signIn });
  $('mcp-note').hidden = Boolean(scope.global);
  $('mcp-add-section').hidden = true;
  $('mcp-new-add').disabled = true;
  showMcpForm({ name: '', transport: 'http', target: '' }, false);
  $('mcp-task').value = '';
  $('mcp-ask').value = '';
  syncMcpAsk();
  $('mcp-error').hidden = true;
  // The last listing shows at once and a fresh one replaces it when it arrives; only a first visit shows the loading state.
  const cached = mcpKnown(scope);
  if (cached) drawMcp(cached);
  else {
    for (const id of ['mcp-failing', 'mcp-removed']) $(id).replaceChildren();
    $('mcp-tab-failing').hidden = $('mcp-tab-removed').hidden = true;
    mcpEmpty.failing = mcpEmpty.removed = true;
    $('mcp-list').replaceChildren(loadingState());
  }
  if (!scope.global) $('mcp-dialog').showModal();
  const saving = mcpSaving;
  const result = await fetchMcp(scope, 30_000);
  if (mcpScope !== scope || mcpSaving !== saving) return;
  if (!cached || !result?.error) {
    if (!cached || JSON.stringify(result) !== JSON.stringify(cached)) drawMcp(result);
  } else showStatus('mcp-error', result.error, true);
}

function syncMcpTarget() {
  const stdio = $('mcp-new-transport').value === 'stdio';
  $('mcp-new-target').setAttribute('aria-label', stdio ? t('task.command') : t('mcp.add.url'));
  $('mcp-new-target').placeholder = stdio ? t('mcp.add.command-placeholder') : t('mcp.add.url-placeholder');
}

function showMcpForm(server, open = true) {
  $('mcp-new-name').value = server.name;
  $('mcp-new-transport').value = server.transport;
  $('mcp-new-target').value = server.target;
  syncMcpTarget();
  showStatus('mcp-add-status', '');
  if (!open) return;
  showMcpSection('add');
  (server.name ? $('mcp-new-add') : $('mcp-new-name')).focus();
}

mcpBody.onchange = ({ target }) => {
  if (!target.matches('input[data-name]')) return;
  const checked = target.checked;
  saveMcp('mcp-error', () => {
    if (target.checked !== checked) return;
    target.checked = !checked;
    target.dispatchEvent(new Event('input'));
  });
};
// The AI fallback is one request at low effort, as mcp_from_prompt in organizer.rs sends it: ~1,400 tokens of overhead, ~110 of instructions, ~80 out, plus the description.
const mcpAskTokens = (text) => 1590 + Math.ceil(text.length / 4);
function syncMcpAsk() {
  $('mcp-ask-run').disabled = !$('mcp-ask').value.trim();
  $('mcp-ask-ai').hidden = true;
  $('mcp-ask-cost').textContent = '';
}
// A server the Deck already knows by name, or a URL, needs no search.
function knownMcp(text) {
  const lower = text.toLowerCase().replace(/\/+$/, '');
  const known = MCP_RECOMMENDED.find((server) => server.name === lower || server.target.toLowerCase() === lower);
  if (known) return known;
  if (!/^https:\/\/\S+$/i.test(text)) return null;
  try {
    const host = new URL(text).hostname.split('.').find((part) => !['mcp', 'www', 'api'].includes(part)) ?? 'server';
    return { name: host.replace(/[^A-Za-z0-9_-]/g, '-'), transport: /\/sse\/?$/.test(text) ? 'sse' : 'http', target: text };
  } catch {
    return null;
  }
}
$('mcp-ask').oninput = syncMcpAsk;
$('mcp-ask').onkeydown = (event) => {
  if (event.key !== 'Enter') return;
  event.preventDefault();
  $('mcp-ask-run').click();
};
// Free first: a known server or a URL, then the official MCP registry. Only when nothing fits does the AI action show, and it runs only when clicked.
$('mcp-ask-run').onclick = async () => {
  const scope = mcpScope;
  const text = $('mcp-ask').value.trim();
  if (!scope || !text || $('mcp-ask-run').disabled) return;
  const known = knownMcp(text);
  if (known) {
    showMcpForm(known);
    $('mcp-ask-cost').textContent = t('mcp.add.check-target');
    return;
  }
  $('mcp-ask-run').disabled = true;
  $('mcp-ask-ai').hidden = true;
  $('mcp-ask-cost').textContent = t('mcp.add.searching');
  const reply = await deck.mcpLookup(text).catch((error) => ({ error: String(error) }));
  if (mcpScope !== scope) return;
  $('mcp-ask-run').disabled = false;
  const server = reply?.server;
  if (server?.name) {
    showMcpForm({ name: server.name, transport: server.transport, target: server.target ?? '' });
    $('mcp-ask-cost').textContent = server.note || t('mcp.add.check-target');
    return;
  }
  const tokens = mcpAskTokens(text);
  const ai = aiChoices.mcp !== 'local';
  $('mcp-ask-cost').textContent = ai ? `${reply?.error ?? t('mcp.add.no-server')} ${tp('mcp.add.estimate', tokens, { count: tokens.toLocaleString(), model: AI_MODELS[aiChoices.mcp] })}.` : (reply?.error ?? t('mcp.add.no-server'));
  $('mcp-ask-ai').hidden = !ai;
};
$('mcp-ask-ai').onclick = async () => {
  const scope = mcpScope;
  const text = $('mcp-ask').value.trim();
  if (!scope || !text || $('mcp-ask-ai').disabled) return;
  $('mcp-ask-ai').disabled = true;
  $('mcp-ask-run').disabled = true;
  $('mcp-ask-cost').textContent = t('mcp.add.asking', { model: AI_MODELS[aiChoices.mcp] });
  const reply = await deck.mcpFromPrompt(text).catch((error) => ({ error: String(error) }));
  $('mcp-ask-ai').disabled = false;
  if (mcpScope !== scope) return;
  syncMcpAsk();
  const server = reply?.server;
  if (reply?.error || !server?.name) {
    $('mcp-ask-cost').textContent = reply?.error ?? t('mcp.add.no-server');
    $('mcp-ask-ai').hidden = false;
    return;
  }
  showMcpForm({ name: server.name, transport: server.transport, target: server.target ?? '' });
  $('mcp-ask-cost').textContent = server.note || t('mcp.add.check-target');
};
$('mcp-new-transport').onchange = syncMcpTarget;
$('mcp-new-add').onclick = async () => {
  const scope = mcpScope;
  if (!scope) return;
  const server = { name: $('mcp-new-name').value.trim(), transport: $('mcp-new-transport').value, target: $('mcp-new-target').value.trim() };
  const result = await deck.mcpAdd(server).catch((error) => ({ error: String(error) }));
  if (mcpScope !== scope) return;
  if (result?.error) return showStatus(scope.global ? 'mcp-add-status' : 'mcp-error', result.error, true);
  $('mcp-error').hidden = false;
  mcpCache.clear();
  showMcpForm({ name: '', transport: 'http', target: '' }, false);
  const section = $('mcp-deck')?.querySelector('.group__rows');
  section?.querySelector('.mcp__empty')?.remove();
  for (const input of mcpBody.querySelectorAll(`input[data-name="${CSS.escape(server.name)}"]`)) input.closest('.ent').remove();
  const row = mcpRow(deckRow(server.name, server.transport === 'stdio' ? { type: 'stdio', command: server.target } : { type: server.transport, url: server.target }, true));
  section?.append(row);
  showMcpSection('servers');
  $('mcp-suggest').querySelector(`[data-name="${CSS.escape(server.name)}"]`)?.remove();
  // On here at once; a failed save leaves it in the Deck, unchecked.
  saveMcp('mcp-error', () => {
    const input = row.querySelector('input');
    input.checked = false;
    input.dispatchEvent(new Event('input'));
  }, t('mcp.add.added', { name: server.name }));
};
function saveMcp(status, revert, text = t('common.saved')) {
  mcpSaving = mcpSaving.then(() => writeMcp().catch(String)).then((error) => {
    if (error) revert();
    showStatus(status, error || text, Boolean(error));
  });
}
// Writes what the rows show when its turn in the queue comes; returns an error message or null.
async function writeMcp() {
  if (!mcpScope || !mcpShown) return null;
  // Only the difference from the global list is kept, and names this list did not show stay as they were.
  const inputs = [...mcpBody.querySelectorAll('.ent input[data-name]')];
  const shown = new Set(inputs.map((input) => input.dataset.name));
  const kept = (names) => new Set((names ?? []).filter((name) => !shown.has(name)));
  const global = new Set(mcpShown.global ?? []);
  const on = kept(mcpScope.global ? mcpShown.global : mcpShown.on);
  const off = kept(mcpShown.off);
  for (const { checked, dataset: { name } } of inputs) {
    if (mcpScope.global) { if (checked) on.add(name); }
    else if (checked && !global.has(name)) on.add(name);
    else if (!checked && global.has(name)) off.add(name);
  }
  const scope = mcpScope.global ? { global: true } : { folder: mcpScope.folder, group: mcpScope.group, workspace: mcpScope.workspace };
  const saved = await deck.mcpSet(scope, [...off], [...on]).catch((error) => ({ error: String(error) }));
  if (saved?.error) return saved.error;
  // An account the list did not show keeps its setting.
  const access = {};
  for (const [name, state] of mcpAccess) {
    const accountsOff = (mcpShown.accountsOff?.[name] ?? []).filter((id) => !state.ids.includes(id));
    accountsOff.push(...state.off);
    access[name] = { accountsOff, delegateOnly: state.mode === 'delegates', auto: state.mode === 'auto' };
    if (state.kinds) access[name].kinds = state.kinds;
  }
  const applied = Object.keys(access).length ? await deck.mcpAccessSet(access).catch((error) => ({ error: String(error) })) : null;
  if (applied?.error) return applied.error;
  // What the next visit shows first: the saved lists and each access choice.
  if (mcpShown) {
    if (mcpScope.global) mcpShown.global = [...on];
    else Object.assign(mcpShown, { on: [...on], off: [...off] });
    for (const [name, change] of Object.entries(access)) {
      const listed = (field, yes) => { mcpShown[field] = [...(mcpShown[field] ?? []).filter((each) => each !== name), ...(yes ? [name] : [])]; };
      mcpShown.accountsOff = { ...mcpShown.accountsOff, [name]: change.accountsOff };
      listed('delegateOnly', change.delegateOnly);
      listed('auto', change.auto);
      if (change.kinds) {
        mcpShown.kinds = { ...mcpShown.kinds, [name]: change.kinds };
        listed('noDelegate', !change.kinds.length);
      }
    }
    mcpRemember(mcpScope, mcpShown);
  }
  mcpCache.clear();
  return null;
}
let pluginsShown = null;
let pluginSuggestion = null;
let pluginJump = null;
let pluginsVisit = 0;

function drawPlugins(result, states = result.states) {
  pluginsShown = result;
  // Frugal comes first and cannot be turned off; the rest take Active, Auto or Off.
  const shown = [...(result.frugal ? [{ ...result.frugal, locked: true }] : []), ...result.plugins];
  settingsTab('extensions', 'plugins').querySelector('.n').textContent = shown.length;
  settingsTab('extensions', 'plugins').querySelector('.n').hidden = false;
  $('plugins-list').replaceChildren(...shown.map((plugin, index) => {
    const row = node('div', 'ent ent--plain');
    const info = node('div', 'ent__text');
    const controls = node('div', 'ent__ctl');
    const name = node('span', 'ent__name');
    const label = node('span', '', plugin.id.split('@')[0]);
    label.dataset.tip = plugin.id;
    name.append(label);
    if (plugin.version) name.append(node('span', 'badge badge--muted', plugin.version));
    info.append(name);
    const description = node('span', 'ent__sub', plugin.description);
    description.dataset.tip = plugin.description;
    info.append(description);
    row.append(info, controls);
    if (plugin.locked) {
      const locked = node('span', 'status lockd');
      locked.innerHTML = '<svg class="icon icon--sm" aria-hidden="true"><use href="#i-lock"/></svg>';
      locked.append(t('mcp.frugal.always'));
      controls.append(locked);
      return row;
    }
    row.dataset.plugin = plugin.id;
    const state = states?.[plugin.id] ?? 'on';
    const group = extensionSegment(`plugin-${index}`, plugin.id, [EXT_ACTIVE, ['auto', 'mcp.access.auto.label'], EXT_OFF], state);
    if (plugin.id.split('@')[0] === pluginJump) {
      requestAnimationFrame(() => {
        if (!row.getClientRects().length) return;
        row.scrollIntoView({ block: 'nearest' });
        group.querySelector('input:checked')?.focus({ preventScroll: true });
      });
    }
    row.dataset.state = state;
    controls.append(group);
    return row;
  }));
  pluginJump = null;
  if (!shown.length) $('plugins-list').append(emptyState(t('plugins.installed.empty')));
}

// The row's radio and data-state hold the state the latest change asked for.
function setPluginState(row, state) {
  row.querySelector(`input[value="${state}"]`).checked = true;
  row.dataset.state = state;
}

// Saves queue on one promise, so quick changes land in order; each writes what the rows show when its turn comes.
let pluginsSaving = Promise.resolve();
function savePlugins(revert, text = t('common.saved')) {
  pluginsSaving = pluginsSaving.then(async () => {
    if (!pluginsShown) return;
    try {
      await deck.pluginsSet(pluginStates());
      showStatus('plugins-error', text);
    } catch (error) {
      revert();
      showStatus('plugins-error', String(error), true);
    }
  });
}

$('plugins-list').onchange = ({ target }) => {
  const row = target.closest('[data-plugin]');
  if (!row) return;
  const previous = row.dataset.state;
  row.dataset.state = target.value;
  savePlugins(() => { if (row.dataset.state === target.value) setPluginState(row, previous); });
};

function pluginStates() {
  const states = { ...pluginsShown.states };
  for (const row of $('plugins-list').querySelectorAll('[data-plugin]')) {
    const state = row.querySelector('input:checked')?.value ?? 'on';
    if (state === 'on') delete states[row.dataset.plugin];
    else states[row.dataset.plugin] = state;
  }
  return states;
}

async function openPlugins() {
  await pluginsSaving; // Queued saves read the rows shown now.
  const visit = ++pluginsVisit;
  pluginsShown = null;
  pluginSuggestion = null;
  $('plugins-confirm').hidden = true;
  $('plugins-error').hidden = true;
  $('plugins-request').value = '';
  $('plugins-task').value = '';
  await loadPlugins(visit);
}

async function loadPlugins(visit = ++pluginsVisit) {
  $('plugins-list').replaceChildren(loadingState());
  try {
    const result = await deck.pluginsList();
    if (visit === pluginsVisit) drawPlugins(result);
  } catch (error) {
    if (visit === pluginsVisit) $('plugins-list').replaceChildren(emptyState(String(error), () => loadPlugins()));
  }
}

let cleanChoices = [];
let cleanVisit = 0;

function cleanActions(item) {
  if (item.kind === 'copy') return ['remove', 'keep'];
  if (item.kind === 'account') return ['import', 'keep'];
  if (item.status === "can't import") return ['keep', 'remove'];
  const places = item.places;
  const desktop = item.kind === 'mcp' && places.some((place) => place.scope === 'desktop')
    && places.every((place) => place.scope === 'desktop' || place.account === 'Deck store');
  return desktop ? ['keep', 'import'] : ['import', 'keep', 'remove'];
}

const CLEAN_ACTION_LABELS = { import: t('settings.general.external.import'), keep: t('clean.action.keep'), remove: t('common.remove') };

function fillClean(id, items, cells) {
  const table = $(id);
  const body = table.tBodies[0];
  table.hidden = !items.length;
  $(`${id}-count`).textContent = tp('clean.item-count', items.length);
  body.replaceChildren();
  for (const item of items) {
    const row = body.insertRow();
    for (const value of cells(item)) row.insertCell().textContent = value;
    const select = node('select', 'settings__select');
    select.setAttribute('aria-label', t(`clean.action-for.${item.kind}`, { name: item.name }));
    // For a plugin the store already has, remove drops only the accounts' copies: the store's stays the one in use.
    for (const action of cleanActions(item)) {
      const label = action === 'remove' && item.status === 'in store' ? t('clean.action.use-store') : CLEAN_ACTION_LABELS[action];
      select.add(new Option(label, action));
    }
    select.value = item.action;
    row.insertCell().append(select);
    cleanChoices.push({ item, select });
  }
}

// Indeterminate while scanning; Apply fills it from the backend's consolidate:progress steps.
function cleanBusy(step, done, total) {
  $('clean-busy').hidden = step == null;
  $('clean-choices').disabled = step != null;
  $('clean-step').textContent = step ?? '';
  const bar = $('clean-progress');
  if (total) { bar.max = total; bar.value = done; } else bar.removeAttribute('value');
}

const placeText = (place) => [place.account, place.scope, place.version ?? place.projectPath].filter(Boolean).join(' / ');

function cleanStatus(text) {
  const status = $('clean-status');
  status.textContent = text;
  status.hidden = !text;
}

// Sessions stay out: removing transcripts while chats run is unsafe, and that stays in the uninstaller.
async function openCleanDialog() {
  const visit = ++cleanVisit;
  cleanChoices = [];
  cleanStatus('');
  $('clean-empty').hidden = true;
  cleanBusy(t('clean.scanning'));
  $('clean-apply').disabled = true;
  for (const id of ['clean-plugins', 'clean-mcp', 'clean-accounts', 'clean-copies-more']) $(id).hidden = true;
  if (!$('clean-dialog').open) $('clean-dialog').showModal();
  try {
    const inventory = await deck.cleanInventory();
    if (visit !== cleanVisit || !$('clean-dialog').open) return;
    fillClean('clean-plugins', inventory.plugins, (item) => [item.name, item.places.map(placeText).join('\n'), item.store_version ?? '—', item.status]);
    fillClean('clean-mcp', inventory.mcp, (item) => [item.name, item.places.map(placeText).join('\n'), item.status]);
    fillClean('clean-accounts', inventory.accounts, (item) => [item.account]);
    // A copy is <account>/plugins/cache/<market>/<plugin>/<version>.
    fillClean('clean-copies', inventory.copies, (item) => {
      const [market, plugin, version] = item.name.split(/[\\/]/).slice(-3);
      return [item.account, `${plugin}@${market}`, version];
    });
    $('clean-copies-more').hidden = !inventory.copies.length;
    $('clean-empty').hidden = Boolean(inventory.plugins.length || inventory.mcp.length || inventory.accounts.length || inventory.copies.length);
  } catch (error) {
    if (visit === cleanVisit && $('clean-dialog').open) cleanStatus(String(error));
  } finally {
    if (visit === cleanVisit) {
      cleanBusy();
      $('clean-apply').disabled = false;
    }
  }
}

for (const button of ['plugins-clean', 'mcp-clean']) {
  $(button).onclick = () => { $('mcp-dialog').close(); settingsDialog.close(); openCleanDialog(); };
}
$('clean-cancel').onclick = () => $('clean-dialog').close();
for (const id of ['mcp', 'settings', 'clean']) $(id + '-close').onclick = () => $(id + '-dialog').close();
$('clean-recommended').onclick = () => { for (const { item, select } of cleanChoices) select.value = item.action; };
$('clean-keep').onclick = () => { for (const { select } of cleanChoices) select.value = 'keep'; };
$('clean-apply').onclick = async () => {
  const picked = cleanChoices
    .filter(({ select }) => select.value !== 'keep')
    .map(({ item, select }) => ({ kind: item.kind, name: item.name, action: select.value }));
  if (!picked.length) { $('clean-dialog').close(); return; }
  const removing = picked.filter((item) => item.action === 'remove').length;
  if (removing && !await askConfirm(tp('clean.remove.title', removing), t('clean.remove.text'), t('common.remove'), true)) return;
  const visit = cleanVisit;
  $('clean-apply').disabled = true;
  cleanStatus('');
  cleanBusy(t('clean.backing-up'), 0, picked.length + 1);
  try {
    const { zip, errors } = await deck.cleanApply(picked);
    const imported = picked.filter((item) => item.kind === 'plugin' && item.action === 'import').map((item) => item.name);
    if (imported.length) errors.push(...await deck.cleanUpdate(imported));
    deck.activityAdd('clean', `Import and clean: ${picked.map((item) => `${item.action} ${item.kind} ${item.name}`).join(', ')}${errors.length ? `. Failed: ${errors.join('; ')}` : ''}${zip ? `. Backup: ${zip}` : ''}`.slice(0, 4000));
    if (visit !== cleanVisit || !$('clean-dialog').open) return;
    if (!errors.length) {
      const count = picked.length;
      const text = tp('clean.applied', count);
      await openCleanDialog();
      if ($('clean-dialog').open && $('clean-status').hidden) showStatus('clean-status', text);
      return;
    }
    cleanStatus([zip ? t('clean.backup', { zip }) : '', ...errors].filter(Boolean).join('\n'));
  } catch (error) {
    deck.activityAdd('clean', `Import and clean failed: ${error}`.slice(0, 4000));
    if (visit === cleanVisit && $('clean-dialog').open) cleanStatus(String(error));
  } finally {
    if (visit === cleanVisit && $('clean-dialog').open) {
      cleanBusy();
      $('clean-apply').disabled = false;
    }
  }
};
deck.onCleanProgress(({ done, total, step }) => {
  if (!$('clean-busy').hidden) cleanBusy(tp('clean.progress', total, { step, done }), done, total);
});
// The best match to install, the other matches as chips to switch to.
function drawPluginSuggestion(results, index = 0) {
  const { id, why } = results[index];
  pluginSuggestion = id;
  $('plugins-suggestion').textContent = t('plugins.install.suggestion', { id, why });
  const others = results.flatMap((result, at) => {
    if (at === index) return [];
    const button = node('button', '', result.id);
    button.type = 'button';
    button.dataset.tip = result.why;
    button.onclick = () => {
      drawPluginSuggestion(results, at);
      $('plugins-install').focus();
    };
    return [button];
  });
  $('plugins-others').replaceChildren(...others);
  $('plugins-others').hidden = !others.length;
}
$('plugins-find').onclick = async () => {
  const request = $('plugins-request').value.trim();
  if (!request) return;
  const visit = pluginsVisit;
  $('plugins-find').disabled = true;
  $('plugins-confirm').hidden = true;
  pluginSuggestion = null;
  try {
    const result = await deck.pluginFind(request);
    if (visit !== pluginsVisit || !settingsDialog.open) return;
    if (result.none) { $('plugins-error').textContent = result.none; $('plugins-error').hidden = false; return; }
    drawPluginSuggestion(result.results);
    $('plugins-confirm').hidden = false;
  } catch (error) {
    if (visit === pluginsVisit) { $('plugins-error').textContent = String(error); $('plugins-error').hidden = false; }
  } finally { $('plugins-find').disabled = false; }
};
$('plugins-install-cancel').onclick = () => { pluginSuggestion = null; $('plugins-confirm').hidden = true; };
$('plugins-install').onclick = async () => {
  if (!pluginSuggestion || !pluginsShown) return;
  const visit = pluginsVisit;
  $('plugins-install').disabled = true;
  try {
    const output = await deck.pluginInstall(pluginSuggestion);
    const result = await deck.pluginsList();
    if (visit !== pluginsVisit || !settingsDialog.open) return;
    drawPlugins(result, pluginStates());
    pluginSuggestion = null;
    $('plugins-confirm').hidden = true;
    $('plugins-error').textContent = output;
    $('plugins-error').hidden = false;
  } catch (error) {
    if (visit === pluginsVisit) { $('plugins-error').textContent = String(error); $('plugins-error').hidden = false; }
  } finally { $('plugins-install').disabled = false; }
};

for (const prefix of ['mcp', 'plugins']) {
  $(prefix + '-forget-picks').onclick = async () => {
    const button = $(prefix + '-forget-picks');
    button.disabled = true;
    try {
      await deck.autoPicksClear();
      showStatus(prefix + '-error', t('common.forgot-picks'));
    } catch (error) {
      showStatus(prefix + '-error', String(error), true);
    } finally { button.disabled = false; }
  };
  $(prefix + '-recommend').onclick = async () => {
    const task = $(prefix + '-task').value.trim();
    if (!task || (prefix === 'mcp' ? !mcpShown : !pluginsShown)) return;
    const scope = mcpScope;
    const visit = pluginsVisit;
    const button = $(prefix + '-recommend');
    const message = $(prefix + '-error');
    button.disabled = true;
    try {
      const reply = await deck.recommend(task);
      if (!(prefix === 'mcp' ? mcpOpen() : settingsDialog.open) || (prefix === 'mcp' ? scope !== mcpScope : visit !== pluginsVisit)) return;
      if (!Object.keys(reply.mcp).length && !Object.keys(reply.plugins).length) return showStatus(prefix + '-error', t('common.recommend.none'));
      // Applied and saved at once; a failed save puts back each choice nobody changed since.
      const undo = [];
      if (prefix === 'mcp') {
        for (const input of mcpBody.querySelectorAll('.ent input[data-name]')) {
          const suggestion = reply.mcp[input.dataset.name];
          if (!suggestion || input.disabled) continue;
          const checked = input.checked;
          input.checked = suggestion.state !== 'off';
          const applied = input.checked;
          input.dispatchEvent(new Event('input'));
          undo.push(() => {
            if (input.checked !== applied) return;
            input.checked = checked;
            input.dispatchEvent(new Event('input'));
          });
          input.closest('.ent').dataset.tip = suggestion.why;
          const state = mcpAccess.get(input.dataset.name);
          if (!state) continue;
          const mode = state.mode;
          state.mode = ['auto', 'delegates'].includes(suggestion.state) ? suggestion.state : 'checked';
          const next = state.mode;
          undo.push(() => { if (state.mode === next) { state.mode = mode; drawAccessButton(state); } });
          drawAccessButton(state);
        }
      } else {
        for (const row of $('plugins-list').querySelectorAll('[data-plugin]')) {
          const suggestion = reply.plugins[row.dataset.plugin];
          if (!suggestion) continue;
          if (row.querySelector(`input[value="${CSS.escape(suggestion.state)}"]`)) {
            const previous = row.dataset.state;
            setPluginState(row, suggestion.state);
            undo.push(() => { if (row.dataset.state === suggestion.state) setPluginState(row, previous); });
          }
          row.dataset.tip = suggestion.why;
        }
      }
      if (prefix === 'mcp') showMcpSection('servers');
      const revert = () => { for (const step of undo) step(); };
      if (prefix === 'mcp') saveMcp('mcp-error', revert, t('common.suggestions-applied'));
      else savePlugins(revert, t('common.suggestions-applied'));
    } catch (error) {
      message.textContent = String(error);
      message.hidden = false;
    } finally { button.disabled = false; }
  };
}

// The chat popover: the MCP servers or plugins on in the open chat. Its switches write the chat's own rules, a diff on top of the rules it inherits
// that every session of its handoff chain launches with.
const rulesPop = $('chat-pop');
const rulesContent = $('chat-content');
const rulesPicker = $('chat-picker');
const rulesAdd = $('chat-add');
const rulesChip = $('scope-chip');
const rulesBack = $('chat-back');
const rulesSearch = rulesPicker.querySelector('input');
const rulesIsOpen = () => rulesPop.matches(':popover-open');
// What the popover shows: { chat, kind, status: 'loading' | 'error' | 'ready', root, diff, items, inherited, health, saveError }.
let rulesView = null;
let rulesTrigger = null;
let rulesVisit = 0;
// Saves queue on one promise, so quick changes land in order.
let rulesSaving = Promise.resolve();

// A floating surface above or below its button, kept inside the window.
function popPosition(pop, trigger, above = false) {
  if (!trigger || !pop.matches(':popover-open')) return;
  const box = trigger.getBoundingClientRect();
  const gap = 4;
  const edge = 8;
  const top = above || box.bottom + gap + pop.offsetHeight > innerHeight - edge ? box.top - gap - pop.offsetHeight : box.bottom + gap;
  pop.style.top = `${Math.max(edge, top)}px`;
  pop.style.left = `${Math.max(edge, Math.min(box.right - pop.offsetWidth, innerWidth - pop.offsetWidth - edge))}px`;
}
addEventListener('resize', () => popPosition(rulesPop, rulesTrigger, true));

// A chat's group and workspace: the index's once it is listed, else the ones it started with. A handoff not listed yet is placed by the session it came from.
function chatPlace(chat) {
  const placed = chatsById.get(currentIndex?.sessions.find((s) => s.id === (chat.linkFrom ?? chat.id))?.chatId);
  return { group: chat.group || placed?.topic || null, space: placed?.space ?? chat.pendingSpace ?? null };
}
// Where the rules a chat inherits come from: its group, else its workspace, else All chats.
const rulesSource = ({ group, space }) => (group ? { type: 'group', name: groupLabel(group) } : space ? { type: 'workspace', name: space } : { type: 'all', name: '' });
// The scope MCP listings run in: the same one the chat's launch reads, the most specific.
const chatMcpScope = (chat, { group, space }) => (group ? { group, folder: chat.cwd } : space ? { workspace: space, folder: chat.cwd } : { folder: chat.cwd });
// Sessions that start a fresh rules chain though they stay linked to their parent.
const rulesRoots = new Set();
deck.chainRulesRoots().then((ids) => ids.forEach((id) => rulesRoots.add(id)), () => {});
const rulesSession = (chat) => chat.detach || rulesRoots.has(chat.id) ? chat.id : chat.linkFrom ?? chat.id;
const chainRoot = (chat) => rulesRoot((id) => currentIndex?.sessions.find((s) => s.id === id)?.parentId, rulesRoots, rulesSession(chat));
const chatsOfChain = (root) => [...chats.values()].filter((chat) => chainRoot(chat) === root);

function mcpHealth(result) {
  const health = new Map();
  for (const [name, config] of Object.entries(result.deck ?? {})) {
    const remote = config.type !== 'stdio';
    if (remote && (result.needsAuth ?? []).includes(name)) health.set(name, { tone: 'warn', label: t('mcp.status.needs-sign-in'), row: { name, deck: true, signInOn: [] } });
    else health.set(name, { tone: 'ok', label: t(!remote ? 'mcp.status.local' : (result.signedIn ?? []).includes(name) ? 'mcp.status.signed-in' : 'mcp.status.checked') });
  }
  for (const server of result.servers ?? []) {
    if (health.has(server.name)) continue;
    const { short, failingAccounts, connected, auth, tone } = serverHealth(server);
    health.set(server.name, { tone, label: connected ? t('rules.status.connected') : auth ? t('mcp.status.needs-sign-in') : short,
      row: auth ? { name: server.name, deck: false, signInOn: failingAccounts.length ? failingAccounts : server.accounts } : undefined });
  }
  return health;
}

// fresh: a listing newer than the last 30 seconds, after a sign-in.
async function loadRules(fresh = false) {
  const visit = ++rulesVisit;
  const chat = chats.get(activeId);
  const view = rulesView = { chat, kind: rulesTrigger.dataset.chat, status: 'loading' };
  drawRules();
  try {
    const place = chatPlace(chat);
    await rulesSaving; // A listing reads the rules saved so far.
    const data = await deck.chatRules({ id: rulesSession(chat), folder: chat.cwd, group: place.group, space: place.space });
    const ready = (fields) => {
      if (visit !== rulesVisit) return;
      Object.assign(view, { status: 'ready', root: data.root, diff: view.diff ?? data.diff, ...fields });
      drawRules();
    };
    if (view.kind === 'plugins') {
      const list = await deck.pluginsList();
      const off = new Set(data.pluginsOff);
      const items = list.plugins.map((plugin) => ({ id: plugin.id, name: plugin.id.split('@')[0], full: plugin.id }));
      return ready({ items, inherited: new Set(items.map((item) => item.id).filter((id) => !off.has(id))), health: new Map() });
    }
    const param = chatMcpScope(chat, place);
    const inherited = effectiveSet(data.mcp.global, data.mcp.scopes);
    const show = (result) => ready({ items: extMcpData({ type: 'folder', name: chat.cwd, folder: chat.cwd }, result).items, inherited, health: mcpHealth(result) });
    // The last listing shows at once and a fresh one replaces it when it arrives.
    const cached = fresh ? null : mcpKnown(param);
    if (cached) show(cached);
    const result = await fetchMcp(param, fresh ? 0 : 30_000);
    if (result?.error) throw new Error(result.error);
    if (!cached || JSON.stringify(result) !== JSON.stringify(cached)) show(result);
  } catch (error) {
    if (visit !== rulesVisit || view.status === 'ready') return;
    Object.assign(view, { status: 'error', error: String(error?.message ?? error) });
    drawRules();
  }
}

function rulesRow(item, active) {
  const { kind, diff, health } = rulesView;
  const chain = chainOf(diff, kind);
  const state = health.get(item.id) ?? { tone: kind === 'plugins' ? 'ok' : 'off', label: t(kind === 'plugins' ? 'rules.status.loaded' : 'mcp.status.not-listed') };
  const tone = active ? state.tone : 'off';
  const label = active ? state.label : t('mcp.status.off');
  const row = node('div', 'pop-row');
  const text = node('span', 'pop-row__text');
  const name = node('span', 'pop-row__name', item.name);
  if (item.full !== item.name) name.dataset.tip = item.full;
  const dot = node('span', `dot dot--${tone}`);
  dot.dataset.tip = label;
  dot.append(node('span', '', label));
  text.append(name, dot);
  const ctl = node('div', 'pop-row__ctl');
  if (chain.on.includes(item.id)) ctl.append(node('span', 'badge', t('rules.badge.added')));
  else if (chain.off.includes(item.id)) ctl.append(node('span', 'badge badge--muted', t('extensions.badge.off')));
  if (active && state.row) {
    const signIn = extAction('sign-in', state.row.deck ? 'mcp.sign-in.once' : 'account.steps.sign-in', item, () => openMcpLogin(state.row, rulesView.chat.cwd, () => { if (rulesIsOpen()) loadRules(true); }));
    ctl.append(signIn);
  }
  const toggle = node('input', 'switch');
  toggle.type = 'checkbox';
  toggle.setAttribute('role', 'switch');
  toggle.checked = active;
  toggle.dataset.id = item.id;
  toggle.setAttribute('aria-label', t('rules.switch', { name: item.name }));
  toggle.onchange = () => setRule(item.id, toggle.checked);
  ctl.append(toggle);
  row.append(text, ctl);
  return row;
}

function drawRules() {
  const view = rulesView;
  const { kind, chat } = view;
  const ready = view.status === 'ready';
  const source = rulesSource(chatPlace(chat));
  const own = ready && hasRules(view.diff);
  $('chat-pop-title').textContent = t(kind === 'mcp' ? 'mcp.title' : 'plugins.title');
  rulesChip.textContent = t(own ? 'rules.chip.own' : `rules.chip.${source.type}`, { name: source.name });
  rulesChip.dataset.tip = t(own ? 'rules.chip.tip.own' : `rules.chip.tip.${source.type}`, { name: source.name });
  rulesChip.classList.toggle('scope-chip--own', own);
  $('chat-hint').hidden = rulesBack.hidden = !own;
  rulesBack.textContent = t(`rules.back.${source.type}`);
  rulesAdd.disabled = !ready;
  rulesContent.setAttribute('aria-busy', String(view.status === 'loading'));
  if (view.status === 'loading') rulesContent.replaceChildren(Object.assign(node('p', 'pop-state is-loading', t('rules.loading')), { role: 'status' }));
  else if (view.status === 'error') {
    const box = node('div', 'pop-state');
    const message = node('span', 'dot dot--bad');
    message.dataset.tip = view.error;
    message.append(node('span', '', t('rules.error')));
    const retry = node('button', 'btn btn--ghost inline', t('common.retry'));
    retry.type = 'button';
    retry.onclick = () => {
      loadRules();
      rulesChip.focus();
    };
    box.append(message, retry);
    rulesContent.replaceChildren(box);
  } else {
    const active = effectiveSet(view.inherited, [], chainOf(view.diff, kind));
    const off = new Set(chainOf(view.diff, kind).off);
    const rows = view.items.filter((item) => active.has(item.id) || off.has(item.id)).map((item) => rulesRow(item, active.has(item.id)));
    const parts = [];
    if (rows.length) {
      const list = node('div', 'pop-list');
      list.append(...rows);
      parts.push(list);
    } else parts.push(node('p', 'pop-state', t(`rules.empty.${kind}`)));
    if (view.saveError) {
      const failed = node('span', 'dot dot--bad');
      failed.append(node('span', '', view.saveError));
      const line = node('p', 'pop-state');
      line.append(failed);
      parts.push(line);
    }
    rulesContent.replaceChildren(...parts);
  }
  if (ready && !rulesPicker.hidden) drawRulesPicker();
  popPosition(rulesPop, rulesTrigger, true);
}

function drawRulesPicker() {
  const { items, kind, diff, inherited } = rulesView;
  const active = effectiveSet(inherited, [], chainOf(diff, kind));
  const query = rulesSearch.value.trim().toLowerCase();
  const list = items.filter((item) => !active.has(item.id) && item.name.toLowerCase().includes(query));
  rulesPicker.querySelector('.catalog-list').replaceChildren(...(list.length ? list.map((item) => {
    const row = node('div', 'pop-row');
    row.append(node('span', 'pop-row__text', item.name), extAction('pick', 'common.add', item, () => {
      toggleRulesPicker(false);
      setRule(item.id, true);
    }));
    return row;
  }) : [node('p', 'pop-state', t(query ? 'extensions.picker.no-match' : 'extensions.picker.none'))]));
  popPosition(rulesPop, rulesTrigger, true);
}

function toggleRulesPicker(show) {
  rulesPicker.hidden = !show;
  rulesAdd.setAttribute('aria-expanded', String(show));
  if (show) {
    rulesSearch.value = '';
    drawRulesPicker();
    rulesSearch.focus();
  }
  popPosition(rulesPop, rulesTrigger, true);
}

// A change shows at once and saves in turn; the chat's chain restarts its open chats once idle, as after a plugin change.
function commitRules(view, diff) {
  view.diff = diff;
  view.saveError = '';
  if (view === rulesView) drawRules();
  rulesSaving = rulesSaving.then(() => deck.chainRulesSet(view.root, diff)).catch((error) => {
    view.saveError = String(error?.message ?? error);
    if (view === rulesView) drawRules();
  });
  queueChatRefresh(chatsOfChain(view.root), 'rules');
}

function setRule(id, active) {
  const view = rulesView;
  commitRules(view, setActive(view.diff, view.kind, id, active, view.inherited));
  (rulesContent.querySelector(`input[data-id="${CSS.escape(id)}"]`) ?? rulesAdd).focus();
}

function showRules(button) {
  if (!chats.get(activeId)) return;
  rulesTrigger?.setAttribute('aria-expanded', 'false');
  rulesTrigger = button;
  toggleRulesPicker(false);
  if (!rulesIsOpen()) rulesPop.showPopover({ source: button });
  button.setAttribute('aria-expanded', 'true');
  loadRules();
  rulesChip.focus();
}

for (const button of document.querySelectorAll('[data-chat]')) {
  button.onclick = (event) => {
    event.preventDefault();
    if (rulesTrigger === button && rulesIsOpen()) rulesPop.hidePopover();
    else showRules(button);
  };
}
$('mcp-servers').onpointerenter = () => {
  const chat = chats.get(activeId);
  if (chat) fetchMcp(chatMcpScope(chat, chatPlace(chat)), 30_000);
};
rulesAdd.onclick = () => toggleRulesPicker(rulesPicker.hidden);
rulesSearch.oninput = drawRulesPicker;
rulesPop.addEventListener('toggle', (event) => {
  if (event.newState !== 'closed') return;
  rulesTrigger?.setAttribute('aria-expanded', 'false');
  toggleRulesPicker(false);
  rulesVisit++;
  if (document.activeElement === document.body) rulesTrigger?.focus();
});
// Back to the rules the chat inherits: act now, then Undo.
rulesBack.onclick = () => {
  const view = rulesView;
  const previous = view.diff;
  commitRules(view, emptyDiff());
  showUndo(t('rules.reset.done'), () => commitRules(view, previous));
  rulesAdd.focus();
};
$('chat-manage').onclick = () => {
  const { chat, kind } = rulesView;
  const place = chatPlace(chat);
  rulesPop.hidePopover();
  openExtensions(kind, place.group ? { type: 'group', name: place.group, folder: chat.cwd } : place.space ? { type: 'workspace', name: place.space, folder: chat.cwd } : { type: 'all' });
};
// Settings > Extensions: MCP servers or plugins for All chats, or what one workspace or group changes on top of them.
let extKind = 'plugins';
// { type: 'all' }, or { type: 'workspace' | 'group', name, folder }: MCP lists run in the folder of one of its chats.
let extScope = { type: 'all' };
let extData = null;
let extVisit = 0;
// Saves queue on one promise, so quick changes land in order.
let extSaving = Promise.resolve();
const extSelect = $('ext-scope');
const extPicker = $('ext-picker');
const extAdd = $('ext-add');
const extSearch = extPicker.querySelector('input');
const extKey = (scope) => (scope.type === 'all' ? 'all' : `${scope.type}:${scope.name}`);
const extGroups = ['ext-inheritance', 'ext-changes', 'ext-chains'];
const groupFolder = (key) => currentIndex?.sessions.find((s) => chatsById.get(s.chatId)?.topic === key)?.cwd;
// Only a workspace or group with a chat folder can list its servers.
const extScopes = () => [
  { type: 'all' },
  ...spaceNames.map((name) => ({ type: 'workspace', name, folder: spaceFolder(name) })),
  ...groupNames.map((name) => ({ type: 'group', name, folder: groupFolder(name) })),
].filter((scope) => scope.type === 'all' || scope.folder);

function drawExtScopes() {
  const scopes = extScopes();
  extScope = scopes.find((scope) => extKey(scope) === extKey(extScope)) ?? scopes[0];
  for (const option of extSelect.querySelectorAll('option')) option.remove();
  extSelect.append(...scopes.map((scope) => {
    const name = scope.type === 'group' ? groupLabel(scope.name) : scope.name;
    const option = new Option('', extKey(scope));
    const body = node('span', 'opt', t(`extensions.scope.${scope.type}`, { name }));
    body.append(node('small', '', t(`extensions.scope.${scope.type}.hint`, { name })));
    option.append(body);
    return option;
  }));
  extSelect.value = extKey(extScope);
}

function loadExtensions(kind) {
  extKind = kind ?? extKind;
  drawExtScopes();
  drawExtensions();
}

// The sidebar menus open a workspace or group here; the toolbar opens its segment.
async function openExtensions(kind = extKind, scope = { type: 'all' }) {
  settingsSubs.extensions = kind;
  extScope = scope;
  await openSettings('extensions');
}

function drawExtensions() {
  const global = extScope.type === 'all';
  $('ext-scope').closest('section').dataset.scope = extScope.type;
  $('ext-mcp').hidden = $('ext-mcp-guide').hidden = extKind !== 'mcp';
  $('ext-plugins').hidden = $('ext-plugins-guide').hidden = extKind !== 'plugins';
  const scoped = $('ext-scoped');
  scoped.dataset.kind = extKind;
  $(`ext-${extKind}`).append(scoped);
  $('ext-inherited').open = $('ext-chains-details').open = false;
  closeExtPicker();
  extVisit++;
  extData = null;
  if (!global) {
    loadExtChains();
    return loadScoped();
  }
  if (extKind === 'mcp') openMcpDialog({ global: true });
  else openPlugins();
}

extSelect.onchange = () => {
  extScope = extScopes().find((scope) => extKey(scope) === extSelect.value) ?? { type: 'all' };
  drawExtensions();
};

const extMcpScope = ({ type, name, folder }) => ({ [type]: name, folder });

// The servers a scope can show: everything the accounts and the Deck list, less Frugal's own, the removed and the connectors moved to the Deck.
function extMcpData(scope, result) {
  const param = extMcpScope(scope);
  const deckServers = result.deck ?? {};
  const deckUrls = new Set(Object.values(deckServers).map((config) => config.url).filter(Boolean));
  const listed = (result.servers ?? []).filter(({ name, target }) => !(/^claude\.ai /.test(name) && deckUrls.has(target)));
  const gone = new Set((result.removed ?? []).map((entry) => entry.name));
  const names = [...new Set([
    ...listed.map(({ name }) => name),
    ...Object.keys(deckServers),
    ...[...(result.global ?? []), ...(result.on ?? []), ...(result.off ?? [])].filter((name) => !gone.has(name)),
  ])].filter((name) => !name.startsWith('plugin:frugal:'));
  const global = new Set(result.global ?? []);
  const hint = (name) => {
    const config = deckServers[name];
    if (config) return config.url ?? [config.command, ...(config.args ?? [])].filter(Boolean).join(' ');
    const server = listed.find((each) => each.name === name);
    return server ? mcpStatus(server.status).short : t('mcp.status.not-listed');
  };
  return {
    scope, kind: 'mcp',
    items: names.map((name) => ({ id: name, name: mcpLabel(name), full: name, hint: hint(name), parentOn: global.has(name) })),
    on: new Set(result.on ?? []),
    off: new Set(result.off ?? []),
    async save(on, off) {
      const saved = await deck.mcpSet(param, [...off], [...on]);
      if (saved?.error) throw new Error(saved.error);
      mcpCache.clear();
      mcpRemember(param, { ...result, on: [...on], off: [...off] });
    },
  };
}

async function extPluginData(scope) {
  const param = { [scope.type]: scope.name };
  const [result, scoped] = await Promise.all([deck.pluginsList(), deck.pluginsScopeList(param)]);
  return {
    scope, kind: 'plugins',
    items: result.plugins.map((plugin) => ({ id: plugin.id, name: plugin.id.split('@')[0], full: plugin.id, hint: plugin.description, parentOn: result.states?.[plugin.id] !== 'off' })),
    on: new Set(scoped.on),
    off: new Set(scoped.off),
    save: (on, off) => deck.pluginsScopeSet(param, [...off], [...on]),
  };
}

function extState(content) {
  $('ext-state').replaceChildren(content);
  $('ext-state').hidden = false;
  for (const id of extGroups) $(id).hidden = true;
}

async function loadScoped() {
  const visit = extVisit;
  const scope = extScope;
  await extSaving;
  if (visit !== extVisit) return;
  const show = (data) => {
    if (visit !== extVisit) return;
    extData = data;
    drawScoped();
  };
  if (extKind === 'plugins' || !mcpKnown(extMcpScope(scope))) extState(loadingState());
  try {
    if (extKind === 'plugins') return show(await extPluginData(scope));
    const param = extMcpScope(scope);
    // The last listing shows at once and a fresh one replaces it when it arrives.
    const cached = mcpKnown(param);
    if (cached) show(extMcpData(scope, cached));
    const result = await fetchMcp(param, 30_000);
    if (result?.error) throw new Error(result.error);
    if (!extData?.pending && (!cached || JSON.stringify(result) !== JSON.stringify(cached))) show(extMcpData(scope, result));
  } catch (error) {
    if (visit === extVisit && !extData) extState(emptyState(String(error?.message ?? error), () => { extState(loadingState()); loadScoped(); }));
    else if (visit === extVisit) showStatus('ext-status', String(error?.message ?? error), true);
  }
}

function extEntity(item, sub, ...controls) {
  const row = node('div', 'ent ent--plain');
  const text = node('div', 'ent__text');
  const title = node('span', 'ent__name');
  const label = node('span', '', item.name);
  if (item.full !== item.name) label.dataset.tip = item.full;
  title.append(label);
  text.append(title);
  if (sub) text.append(node('span', 'ent__sub', sub));
  const ctl = node('div', 'ent__ctl');
  ctl.append(...controls);
  row.append(text, ctl);
  return row;
}

function extAction(act, key, item, run) {
  const button = node('button', 'btn btn--ghost btn--xs', t(key));
  button.type = 'button';
  button.setAttribute('aria-label', t('extensions.action', { action: t(key), name: item.name }));
  button.dataset.act = act;
  button.dataset.id = item.id;
  button.onclick = run;
  return button;
}

const extButton = (act, id) => $('ext-scoped').querySelector(`[data-act="${act}"][data-id="${CSS.escape(id)}"]`);
const extMode = (id) => extButton('mode', id)?.querySelector('input:checked');

function setExtRule({ on, off }, id, value) {
  on.delete(id);
  off.delete(id);
  if (value === 'on') on.add(id);
  if (value === 'off') off.add(id);
}

// Apply changes immediately and serialize writes for both scoped catalogs.
function extChange(mutate, focus) {
  const data = extData;
  data.saved ??= [new Set(data.on), new Set(data.off)];
  mutate(data);
  const next = [new Set(data.on), new Set(data.off)];
  data.pending = next;
  drawScoped();
  focus?.()?.focus();
  extSaving = extSaving.then(() => data.save(...next)).then(() => {
    data.saved = next;
    showStatus('ext-status', t('common.saved'));
  }, (error) => {
    if (extData === data && data.pending === next) {
      [data.on, data.off] = data.saved.map((values) => new Set(values));
      drawScoped();
    }
    showStatus('ext-status', String(error?.message ?? error), true);
  });
}

function drawScoped() {
  const { items, on, off, scope } = extData;
  const level = scope.type;
  const changed = (id) => on.has(id) || off.has(id);
  $('ext-state').hidden = true;
  for (const id of extGroups) $(id).hidden = false;
  const inherited = items.filter((item) => item.parentOn && !changed(item.id));
  $('ext-inherit-summary').textContent = t('extensions.inherits', { count: inherited.length });
  $('ext-inherited-list').replaceChildren(...(inherited.length
    ? inherited.map((item) => extEntity(item, item.hint, extAction('change', 'extensions.change', item,
      () => extChange((data) => setExtRule(data, item.id, 'on'), () => extMode(item.id)))))
    : [node('p', 'pop-state', t('extensions.inherited.empty'))]));
  const changes = items.filter((item) => changed(item.id));
  $('ext-changes-title').textContent = t(`extensions.changes.${level}`);
  $('ext-overrides').hidden = !changes.length;
  $('ext-overrides-empty').hidden = changes.length > 0;
  $('ext-overrides-empty').querySelector('strong').textContent = t(`extensions.empty.${level}`);
  $('ext-overrides').replaceChildren(...changes.map((item) => {
    const group = extensionSegment(`ext-mode-${item.id}`, item.name, [EXT_ACTIVE, EXT_OFF], off.has(item.id) ? 'off' : 'on');
    group.dataset.act = 'mode';
    group.dataset.id = item.id;
    group.onchange = ({ target }) => extChange((data) => setExtRule(data, item.id, target.value), () => extMode(item.id));
    const reset = extAction('reset', 'extensions.reset', item, () => extChange(
      (data) => setExtRule(data, item.id),
      () => ($('ext-inherited').open ? extButton('change', item.id) : null) ?? extAdd));
    reset.className = 'btn btn--icon btn--ghost';
    reset.dataset.i18nTip = 'extensions.reset';
    reset.dataset.tip = t(reset.dataset.i18nTip);
    reset.replaceChildren(icon('undo'));
    return extEntity(item, item.hint, group, reset);
  }));
  drawExtChains(extChatRules());
  if (extPicker.matches(':popover-open')) drawExtPicker();
}

// Chats with rules of their own on top of this scope's: one row per handoff chain, named by its latest chat.
let extChains = [];
function loadExtChains() {
  return Promise.all([deck.chainRulesList(), deck.chainRulesRoots()]).then(([list, roots]) => {
    extChains = list;
    for (const id of roots) rulesRoots.add(id);
    if (extData) drawExtChains(extChatRules());
  }, (error) => deck.debugLog('extensions', `Could not list chats with their own rules: ${error}`));
}

function extChatRules() {
  return extChains.flatMap(({ root, diff }) => {
    const chat = chatsById.get(currentIndex.sessions.find((s) => s.id === root)?.chatId ?? root);
    if (!chat || !hasRules(diff, extKind)) return [];
    const place = chat.space ?? currentIndex.workspaces?.[chat.topic] ?? currentIndex.workspaces?.[chat.cwd];
    const inScope = extScope.type === 'group' ? chat.topic === extScope.name : Boolean(place) && withinSpace(place, extScope.name, currentIndex);
    return inScope ? [{ root, diff, name: chat.title, sessions: 1 + chat.earlier.length, ...chainOf(diff, extKind) }] : [];
  });
}

const setChainRules = (root, diff) => deck.chainRulesSet(root, diff).then(loadExtChains).then(() => queueChatRefresh(chatsOfChain(root), 'rules'));

// Back to the rules the chat inherits: act now, then Undo.
async function extChainReset(chain) {
  const cleared = { ...chain.diff, ...Object.fromEntries(RULE_KEYS[extKind].map((key) => [key, []])) };
  try {
    await setChainRules(chain.root, cleared);
  } catch (error) {
    return showStatus('ext-status', String(error?.message ?? error), true);
  }
  showUndo(t('extensions.chain-reset.done', { name: chain.name }), () => setChainRules(chain.root, chain.diff).catch((error) => showStatus('ext-status', String(error?.message ?? error), true)));
  (document.querySelector('#ext-chains-list [data-act="chain-reset"]') ?? $('ext-chains-summary').closest('summary')).focus();
}

function drawExtChains(chains) {
  $('ext-chains-summary').textContent = chains.length ? tp('extensions.chats', chains.length) : t('extensions.chats-none');
  const label = (id) => (extKind === 'plugins' ? id.split('@')[0] : mcpLabel(id));
  $('ext-chains-list').replaceChildren(...(chains.length
    ? chains.map((chain) => extEntity({ id: chain.root, name: chain.name, full: chain.name },
      tp('extensions.chain.meta', chain.sessions, { rules: [...chain.on.map((id) => `+${label(id)}`), ...chain.off.map((id) => `\u2212${label(id)}`)].join(', ') }),
      extAction('chain-reset', 'extensions.reset', { id: chain.root, name: chain.name }, () => extChainReset(chain))))
    : (() => {
      const box = node('div', 'empty');
      box.append(node('strong', '', t('extensions.chats-empty')), node('p', 'row__hint', t(`extensions.chats-hint.${extScope.type}`)));
      return [box];
    })()));
}

const extPosition = () => popPosition(extPicker, extAdd);

// The catalog is every extension of All chats; this scope's picker lists the ones not on here.
function drawExtPicker() {
  const { items, on, off } = extData;
  const query = extSearch.value.trim().toLowerCase();
  const list = items.filter((item) => !on.has(item.id) && !off.has(item.id) && item.name.toLowerCase().includes(query));
  extPicker.querySelector('.catalog-list').replaceChildren(...(list.length ? list.map((item) => {
    const row = node('div', 'pop-row');
    const add = extAction('pick', 'common.add', item, () => {
      extPicker.hidePopover();
      extChange((data) => setExtRule(data, item.id, 'on'), () => extMode(item.id) ?? extAdd);
    });
    row.append(node('span', 'pop-row__text', item.name), add);
    return row;
  }) : [node('p', 'pop-state', t(query ? 'extensions.picker.no-match' : 'extensions.picker.none'))]));
  extPosition();
}

function closeExtPicker() {
  if (extPicker.matches(':popover-open')) extPicker.hidePopover();
}

extAdd.onclick = (event) => {
  event.preventDefault();
  if (extPicker.matches(':popover-open')) return closeExtPicker();
  if (!extData) return;
  extSearch.value = '';
  extPicker.showPopover({ source: extAdd });
  extAdd.setAttribute('aria-expanded', 'true');
  drawExtPicker();
  extSearch.focus();
};
extPicker.addEventListener('toggle', () => {
  if (!extPicker.matches(':popover-open')) extAdd.setAttribute('aria-expanded', 'false');
});
extSearch.oninput = drawExtPicker;
addEventListener('resize', extPosition);

$('settings-admin').onchange = async (event) => {
  if (event.target.checked) {
    event.target.checked = false; // Stays off until the warning is accepted.
    if (!await askAdmin()) return;
    event.target.checked = true;
  }
  localStorage.setItem('runAsAdmin', event.target.checked);
  if (!event.target.checked) localStorage.removeItem(BOTH_ACCEPTED);
  for (const chat of chats.values()) drawChat(chat);
};
$('settings-details-refresh').onchange = (event) => {
  localStorage.setItem('detailsRefresh', event.target.value);
  startInfoClock();
};
$('settings-roles').onchange = (event) => deck.setRoles(event.target.checked);
for (const [id, key] of [['settings-mic', 'allowMic'], ['settings-clipboard', 'allowClipboard']]) {
  $(id).onchange = (event) => {
    localStorage.setItem(key, event.target.checked);
    applyPermissions();
  };
}
for (const [name, hue, lightness = '82%', chroma = 0.15] of ACCENTS) {
  const swatch = Object.assign(document.createElement('input'), { type: 'radio', name: 'accent', value: hue });
  swatch.setAttribute('aria-label', name);
  swatch.dataset.tip = name;
  swatch.style.setProperty('--hue', hue);
  swatch.style.setProperty('--l', lightness);
  swatch.style.setProperty('--c', chroma);
  $('settings-accent').append(swatch);
}
$('settings-accent').onchange = (event) => {
  localStorage.setItem('accentHue', event.target.value);
  applyAccent();
};
$('settings-keep-transcripts').onchange = (event) => deck.setKeepTranscripts(event.target.checked).catch((error) => showStatus('transcripts-status', t('settings.accounts.keep-transcripts.error', { error }), true));
// Settings > System > Stored sessions: how long the Deck keeps its own copy of each session (archive.rs prunes), and what the copies weigh.
const RETENTION_PRESETS = ['30', '90', '365'];
let retention = 'forever';
let retentionCustom = false;
let archiveSizeRun = 0;
function drawRetention() {
  const select = $('settings-retention');
  const preset = retention === 'forever' || RETENTION_PRESETS.includes(String(retention));
  select.value = retentionCustom || !preset ? 'custom' : String(retention);
  $('settings-retention-days-field').hidden = select.value !== 'custom';
  if (select.value === 'custom') $('settings-retention-days').value = typeof retention === 'number' ? retention : $('settings-retention-days').value || 180;
  const note = $('settings-retention-note');
  note.querySelector('span').textContent = t(select.value === 'forever' ? 'settings.storage.retention.forever-note' : 'settings.storage.retention.warn');
  note.hidden = false;
}
async function drawArchiveSize() {
  const run = ++archiveSizeRun;
  const size = $('settings-archive-size');
  $('settings-archive-size-retry').hidden = true;
  size.textContent = t('settings.storage.size.loading');
  try {
    const bytes = await deck.archiveSize();
    if (run === archiveSizeRun) size.textContent = t('settings.storage.size.value', { size: sizeText(bytes) });
  } catch {
    if (run !== archiveSizeRun) return;
    size.textContent = t('settings.storage.size.error');
    $('settings-archive-size-retry').hidden = false;
  }
}
async function loadRetention() {
  const select = $('settings-retention');
  select.disabled = true;
  drawArchiveSize();
  try {
    retention = await deck.getSessionRetention();
  } catch (error) {
    showStatus('retention-status', t('settings.storage.retention.error', { error }), true);
  }
  retentionCustom = false;
  drawRetention();
  select.disabled = false;
}
async function saveRetention(value) {
  try {
    await deck.setSessionRetention(value);
    retention = value;
    showStatus('retention-status', '');
  } catch (error) {
    showStatus('retention-status', t('settings.storage.retention.error', { error }), true);
  }
  drawRetention();
}
$('settings-retention').onchange = (event) => {
  const value = event.target.value;
  retentionCustom = value === 'custom';
  // Custom waits for a number: nothing is saved, and so nothing is deleted, until then.
  if (retentionCustom) {
    drawRetention();
    $('settings-retention-days').focus();
    return;
  }
  saveRetention(value === 'forever' ? value : Number(value));
};
$('settings-retention-days').onchange = (event) => {
  const days = Number(event.target.value);
  if (!Number.isInteger(days) || days < 1 || days > 36500) return drawRetention();
  saveRetention(days);
};
$('settings-archive-size-retry').onclick = drawArchiveSize;
$('settings-mouse').onchange = async (event) => {
  if (event.target.checked) {
    event.target.checked = false; // Stays off until the warning is accepted.
    if (!await askConfirm(t('settings.chats.mouse.confirm.title'), t('settings.chats.mouse.confirm.text'), t('settings.chats.mouse.confirm.action'))) return;
    event.target.checked = true;
  }
  deck.setMouse(event.target.checked);
};
const VOICE_NOTICES = {
  local: [t('voice.confirm.local.title'), t('voice.confirm.local.text'), t('voice.confirm.local.action')],
  anthropic: [t('voice.confirm.anthropic.title'), t('voice.confirm.anthropic.text'), t('voice.confirm.anthropic.action')],
};
$('settings-voice').onchange = async (event) => {
  const choice = event.target.value;
  event.target.value = voiceMode(); // Stays as it was until the notice is accepted.
  if (await setVoiceMode(choice)) event.target.value = choice;
};
$('settings-voice-model').onchange = (event) => {
  localStorage.setItem('voiceModel', event.target.value);
  checkVoice();
};
function drawSettingsVolume(input) {
  input.style.setProperty('--val', `${input.value}%`);
  $('settings-volume-value').value = t('common.percent', { percent: input.value });
}
$('settings-volume').oninput = (event) => drawSettingsVolume(event.target);
$('settings-volume').onchange = (event) => {
  localStorage.setItem('notifyVolume', event.target.value);
  chime(Number(event.target.value));
};
checkVoice();
$('settings-voice-language').onchange = (event) => localStorage.setItem('voiceLanguage', event.target.value);
$('settings-frugal').onchange = (event) => localStorage.setItem('startWithFrugal', event.target.checked);
$('settings-import-external').onclick = async () => {
  $('settings-import-external').disabled = true;
  try {
    const ids = (await deck.getAllSessions()).filter((s) => !s.deck).map((s) => s.id);
    await deck.importSessions(ids);
    const count = ids.length;
    showStatus('import-status', tp('settings.general.external.imported', count));
  } catch (error) {
    showStatus('import-status', t('settings.general.external.error', { error }), true);
  } finally { updateExternalCount(); }
};
$('settings-ai-excerpts').onchange = (event) => localStorage.setItem('aiSearchExcerpts', event.target.checked);
$('settings-reopen').onchange = (event) => localStorage.setItem('reopenChats', event.target.checked);
const localeName = (tag) => {
  const name = new Intl.DisplayNames([tag], { type: 'language' }).of(tag);
  return name[0].toLocaleUpperCase(tag) + name.slice(1);
};
const systemLanguage = new Option('', '');
const systemLabel = node('span', 'opt', t('settings.general.language.auto'));
systemLabel.append(node('small', '', t('settings.general.language.current', { language: localeName(pickLanguage(null)) })));
systemLanguage.append(systemLabel);
$('settings-language').append(systemLanguage, node('hr'), ...languages.map((tag) => {
  const option = new Option(localeName(tag), tag);
  option.append(node('span', 'opt__meta', tag));
  return option;
}));
$('settings-language').value = languages.includes(localStorage.getItem('language')) ? localStorage.getItem('language') : '';
$('settings-language').onchange = (event) => {
  if (event.target.value) localStorage.setItem('language', event.target.value);
  else localStorage.removeItem('language');
  location.reload();
};
$('settings-tooltips').onchange = (event) => {
  localStorage.setItem('tooltipPlacement', event.target.value);
  aimTooltip(null);
};
$('settings-always-trust').onchange = (event) => {
  if (!event.target.checked) {
    localStorage.setItem('alwaysTrust', false);
    return;
  }
  event.target.checked = false; // Stays off until the warning is accepted.
  $('trust-dialog').returnValue = '';
  $('trust-dialog').showModal();
};
$('trust-dialog').onclose = () => {
  if ($('trust-dialog').returnValue !== 'trust') return;
  localStorage.setItem('alwaysTrust', true);
  $('settings-always-trust').checked = true;
};
const searchField = $('search');
async function openSearch(text = '') {
  searchField.value = '';
  const opening = togglePalette();
  paletteQuery.value = text;
  await opening;
  if (text && palette.open) searchMessages();
}
searchField.onclick = () => openSearch();
searchField.oninput = () => openSearch(searchField.value);
searchField.onkeydown = (event) => {
  if (event.key !== 'Enter' && event.key !== 'ArrowDown') return;
  event.preventDefault();
  openSearch();
};
$('path').onclick = () => {
  const chat = chats.get(activeId);
  if (chat) deck.openLink(chat.cwd);
};
function showChatHistory() {
  const session = currentIndex?.sessions?.find((s) => s.id === activeId);
  if (!session) return;
  showPalette(async () => currentIndex.sessions.filter((s) => s.chatId === session.chatId), resumeSession, t('palette.history-prompt'));
}
function linkChat(anchor) {
  const activeSession = currentIndex?.sessions?.find((s) => s.id === activeId);
  if (!activeSession) return;
  const otherChats = async () => groupChats(await deck.getAllSessions()).filter((c) => c.chatId !== activeSession.chatId);
  if (!activeSession.parentId) {
    showPalette(otherChats, linkTo, t('palette.link-prompt'));
    return;
  }
  const { left, bottom } = anchor.getBoundingClientRect();
  openMenu(left, bottom + 4, [
    { label: t('organize.move-chat'), run: () => showPalette(otherChats, (target) => {
      deck.link(activeSession.id, target.id);
      showUndo(t('organize.moved', { title: target.title }));
    }, t('palette.move-prompt')) },
    { label: t('organize.unlink.label'), run: () => {
      deck.link(activeSession.id, null);
      showUndo(t('organize.unlinked'));
    } },
  ]);
}
async function linkTo(target) {
  const activeSession = currentIndex?.sessions?.find((s) => s.id === activeId);
  deck.link(activeSession.chatId, target.id);
  showUndo(t('organize.linked', { title: target.title }));
}
$('sort').onclick = () => {
  if (!$('sort-groups').hidden) drawSortGroups();
  sortDialog.showModal();
  drawSortEstimate();
};
$('sort-notes').value = localStorage.getItem('sortNotes') ?? '';
$('sort-notes').oninput = (event) => localStorage.setItem('sortNotes', event.target.value);
$('sort-rename').onchange = drawSortEstimate;
$('sort-model').onchange = drawSortEstimate;
$('sort-effort').onchange = drawSortEstimate;
$('sort-nest').checked = localStorage.getItem('sortNest') === 'true';
$('sort-nest').onchange = (event) => {
  localStorage.setItem('sortNest', event.target.checked);
  drawSortEstimate();
};
$('sort-scope').onchange = () => {
  $('sort-groups').hidden = $('sort-scope').value !== 'groups';
  if (!$('sort-groups').hidden) drawSortGroups();
  drawSortEstimate();
};
$('sort-close').onclick = () => sortDialog.close();
$('undo-run').onclick = () => {
  if (undoAction) undoAction();
  else deck.undoLink();
  undoAction = null;
  $('undo-bar').hidden = true;
};
$('undo-close').onclick = () => {
  $('undo-bar').hidden = true;
};

// Deck Rec (Settings > Tools, off by default): the toolbar button and the shortcut open its window (rec.html). While it
// records, the button shows the time and still opens it, and the shortcut stops the recording.
const recorderOn = () => localStorage.getItem('recorder') === 'true';
// Whether a tool's button sits next to the chat. On unless turned off, so a tool switched on before this setting keeps its button.
const toolBarOn = (tool) => localStorage.getItem(`${tool}Bar`) !== 'false';
const settle = (call) => call.catch((error) => ({ error: String(error) }));
// Set while a recording is being prepared for a chat: shows the transcription progress.
let onTranscribe = null;
const clock = (ms) => `${Math.floor(ms / 60000)}:${String(Math.floor(ms / 1000) % 60).padStart(2, '0')}`;
// The recorded time (pauses left out) as of the last 'recorder-state', and when that came.
let recorder = { recording: false, paused: false, ms: 0, at: 0 };
let recorderTimer = null;
// Deck Rec's options, which rec.mjs keeps in localStorage.
// Deck Rec's speech engine: its own choice, else the one picked for dictation.
const recEngine = () => deckRec().engine ?? (voiceMode() === 'anthropic' ? 'anthropic' : 'local');

function deckRec() {
  try {
    return JSON.parse(localStorage.getItem('deckRec')) ?? {};
  } catch {
    return {};
  }
}

function drawRecorder() {
  const button = $('record');
  const on = recorder.recording;
  // Turned off mid-recording, the button stays until the recording stops.
  button.hidden = !(recorderOn() && toolBarOn('recorder')) && !on;
  button.classList.toggle('btn--icon', !on);
  if (on) button.setAttribute('aria-pressed', 'true');
  else button.removeAttribute('aria-pressed');
  button.setAttribute('aria-label', t(on ? 'recorder.open.label' : 'recorder.button.label'));
  button.dataset.tip = t(on ? 'recorder.open.tip' : 'recorder.button.tip');
  $('settings-recordings').disabled = !recorderOn();
  $('settings-recorder-keys').disabled = !recorderOn();
  $('settings-recorder-bar').disabled = !recorderOn();
  // A recording can outlive every chat, so its button keeps the readout open.
  $('readout').hidden = !chats.get(activeId) && !on;
  $('record-time').hidden = !on;
  syncRecorderClock();
}

function syncRecorderClock() {
  clearInterval(recorderTimer);
  if (document.hidden || !recorder.recording) return;
  const tick = () => { $('record-time').textContent = clock(recorder.ms + (recorder.paused ? 0 : Date.now() - recorder.at)).padStart(5, '0'); };
  tick();
  if (!recorder.paused) recorderTimer = setInterval(tick, 1000);
}

function openRec(tab) {
  settle(window.__TAURI__.core.invoke('rec_open', tab ? { tab } : {})).then((result) => {
    if (result?.error) showUndo(t('recorder.open-failed', { error: result.error }), null, true);
  });
}

const toggleRecorder = () => (recorder.recording ? stopRecorder() : openRec());

async function stopRecorder() {
  const result = await settle(deck.recorderStop());
  if (result.error) showUndo(t('recorder.stop-failed', { error: result.error }), null, true);
}

settle(deck.recorderState()).then((state) => {
  if (!state.error) recorder = { recording: state.recording, paused: state.paused === true, ms: state.ms ?? 0, at: Date.now() };
  drawRecorder();
});
deck.onRecorderTranscribe((done, total) => onTranscribe?.(done, total));
window.__TAURI__.event.listen('recorder-state', ({ payload: { state, ms, id } }) => {
  const started = state === 'recording' && !recorder.recording;
  recorder = { recording: state !== 'stopped', paused: state === 'paused', ms: ms ?? 0, at: Date.now() };
  drawRecorder();
  if (state === 'stopped') stopListener(id ?? null);
  if (!started) return;
  // Anthropic voice hears the microphone only when Deck Rec records it and transcribes.
  // frugal: the listener starts with the recording, so Claude Code's own start-up seconds go untranscribed.
  const options = deckRec();
  startListener();
  if (listener) {
    listener.mic = options.mic === true && options.transcribe !== false;
    listener.gain = options.micGain || 1;
    if (!listener.mic) stopListener(null);
  }
});
// The older event still says when the window being recorded closed.
deck.onRecorderState((state) => {
  if (!state.closed) return;
  showUndo(t('recorder.source-closed'), null, true);
  openRec('lib');
});
window.__TAURI__.event.listen('rec-send', ({ payload }) => sendRecording(payload?.id));

$('record').onclick = () => openRec();
$('settings-recorder').onchange = (event) => {
  localStorage.setItem('recorder', event.target.checked);
  drawRecorder();
};
$('settings-recorder-bar').onchange = (event) => {
  localStorage.setItem('recorderBar', event.target.checked);
  drawRecorder();
};
$('settings-recordings').onclick = () => openRec('lib');

// Deck Snap (Settings > Tools, off by default): the toolbar button opens its window (snap.html), and while it is on,
// Alt+Shift+S captures from any app (snap.rs holds that global hotkey).
function snapOn() { return localStorage.getItem('snap') === 'true'; }
function callSnap(command, args) { return settle(window.__TAURI__.core.invoke(command, args)); }
function snapWarning(id, text) {
  const warning = $(id);
  warning.hidden = !text;
  warning.querySelector('span').textContent = text ?? '';
}

function drawSnap() {
  const on = snapOn();
  $('screenshot').hidden = !(on && toolBarOn('snap'));
  $('settings-screenshots').disabled = !on;
  $('settings-snap-keys').disabled = !on;
  $('settings-snap-bar').disabled = !on;
  const combo = shortcutOf('snap');
  callSnap('snap_hotkey', { on, combo }).then((result) => {
    if (result.error) return snapWarning('settings-snap-warn', t('snap.hotkey.failed', { error: result.error }));
    snapWarning('settings-snap-warn', result.failed.length ? t('snap.hotkey.taken', { keys: result.failed.join(', ') }) : null);
  });
}

async function showSnapFolder() {
  const result = await callSnap('snap_folder');
  if (!result.error) $('settings-snap-folder').textContent = result.folder.split(/[\\/]/).filter(Boolean).slice(-2).join('\\');
}

// Deck Snap's Send to chat: the saved image, or the text it read, goes into the open chat's prompt, unsent.
function sendSnap({ path, text } = {}) {
  const chat = chats.get(activeId);
  if (chat?.state !== 'running') return { error: t('snap.no-chat') };
  if (path) attach(chat, [path]);
  else if (text) {
    chat.term.paste(text);
    backToTerminal(chat);
    chat.term.focus();
  } else return { error: t('snap.send.failed') };
  if (settingsDialog.open) settingsDialog.close();
  return { folder: folderName(chat.cwd) };
}
window.__TAURI__.event.listen('snap-send', ({ payload }) => window.__TAURI__.event.emitTo('snap', 'snap-sent', sendSnap(payload)));

const openSnap = async () => {
  const result = await callSnap('snap_open');
  if (result.error) showUndo(t('snap.open-failed', { error: result.error }), null, true);
};
$('screenshot').onclick = openSnap;
$('settings-snap').onchange = (event) => {
  localStorage.setItem('snap', event.target.checked);
  drawSnap();
};
$('settings-snap-bar').onchange = (event) => {
  localStorage.setItem('snapBar', event.target.checked);
  drawSnap();
};
$('settings-screenshots').onclick = async () => {
  const result = await callSnap('snap_reveal');
  snapWarning('settings-snap-folder-warn', result.error ? t('rec.reveal.failed', { error: result.error }) : null);
};
drawSnap();

// Anthropic voice for the recorder's mic: a hidden Claude Code holds Space while recording and its prompt is read after each phrase.
// frugal: Claude Code records the Windows default mic, so a different recorder mic is not what it hears.
let listener = null;
let voiceSaving = null;
const listenWait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const promptReady = (rows) => promptRow(rows) !== -1;

// Viewport rows from cells; dim cells (the prompt's placeholder) are left out unless asked for.
function screenRows(term, dim = false) {
  const buffer = term.buffer.active;
  const cell = buffer.getNullCell();
  return Array.from({ length: term.rows }, (_, row) => {
    const line = buffer.getLine(buffer.viewportY + row);
    let text = '';
    for (let x = 0; line && x < line.length; x++) {
      if (line.getCell(x, cell) && (dim || !cell.isDim())) text += cell.getChars() || (cell.getWidth() ? ' ' : '');
    }
    return text.trimEnd();
  });
}

deck.onData((id, data) => {
  const l = listener;
  if (l?.id !== id) return;
  l.term.write(data, () => {
    // The trust screen's hints are dim, so it is read with them.
    const key = terminalTrustPromptKey(l.term);
    if (!key || Date.now() - (l.trustAt ?? 0) < TRUST_RETRY_MS) return;
    l.trustAt = Date.now();
    deck.input(id, key);
  });
});
deck.onExit((id) => {
  if (listener?.id !== id) return;
  if (!listener.stopping) deck.debugLog('voice', `listener exited: ${screenRows(listener.term, true).filter(Boolean).slice(-6).join(' | ')}`);
  listener.dead = true;
  clearInterval(listener.hold);
});

function startListener() {
  if (listener || recEngine() !== 'anthropic') return;
  const l = (listener = { id: crypto.randomUUID(), term: new Terminal({ cols: 120, rows: 30 }), segments: [], mic: false });
  // Claude Code waits for the terminal's replies (the cursor position query) before it draws.
  l.term.onData((data) => deck.input(l.id, data));
  l.starting = (async () => {
    const result = await settle(deck.listen(l.id));
    // Without a listener the Rust side falls back to whisper.
    if (result?.error) {
      deck.debugLog('voice', `listener failed: ${result.error}`);
      l.dead = true;
      return;
    }
    try {
      l.stream = await navigator.mediaDevices.getUserMedia({ audio: { echoCancellation: false, noiseSuppression: true } });
    } catch (error) {
      deck.debugLog('voice', `listener mic failed: ${error}`);
      l.dead = true;
      return;
    }
    l.context = new AudioContext();
    l.analyser = l.context.createAnalyser();
    l.analyser.fftSize = 1024;
    l.context.createMediaStreamSource(l.stream).connect(l.analyser);
    l.samples = new Float32Array(l.analyser.fftSize);
    l.tick = setInterval(() => listenTick(l), 50);
    deck.debugLog('voice', 'listener ready');
  })();
}

function listenTick(l) {
  if (l.dead || l.collecting || !l.mic || !recorder.recording) return;
  const now = Date.now();
  if (!l.hold) {
    if (!promptReady(screenRows(l.term))) {
      if (now - (l.screenLogged ?? 0) > 10000) {
        l.screenLogged = now;
        deck.debugLog('voice', `waiting for the prompt: ${screenRows(l.term, true).filter(Boolean).join(' | ')}`);
      }
      return;
    }
    l.hold = setInterval(() => deck.input(l.id, ' '), HOLD_MS);
    l.holdStart = now;
    deck.debugLog('voice', 'hold');
    l.speechStart = null;
    return;
  }
  // The boost the user picked says the mic is quiet, so it lowers the gate too.
  // frugal: a fixed RMS gate; an adaptive noise floor is the upgrade.
  l.analyser.getFloatTimeDomainData(l.samples);
  if (Math.sqrt(l.samples.reduce((sum, sample) => sum + sample * sample, 0) / l.samples.length) > 0.01 / (l.gain || 1)) {
    l.speechStart ??= now;
    l.lastSpeech = now;
  }
  if ((l.speechStart && now - l.lastSpeech > 800) || now - l.holdStart > 25000) releaseHold(l);
}

function releaseHold(l) {
  clearInterval(l.hold);
  l.hold = null;
  // The gate can miss a quiet voice that /voice still heard, so every hold is read.
  l.collecting = collectPhrase(l, l.speechStart ?? l.holdStart, l.speechStart ? l.lastSpeech : Date.now()).finally(() => { l.collecting = null; });
}

// The transcript is typed into the prompt: it is read once it stops changing, then cleared for the next phrase.
async function collectPhrase(l, start, end) {
  const begin = Date.now();
  let text = '';
  let since = begin;
  while (Date.now() - begin < 10000) {
    await listenWait(200);
    // The listening meter (a block character) is not text.
    const now = dictatedText(screenRows(l.term)).replace(/[\u2581-\u2588]/g, '').trim();
    if (now !== text) {
      text = now;
      since = Date.now();
    } else if (text ? Date.now() - since >= 1000 : Date.now() - begin >= 4000) break;
  }
  deck.debugLog('voice', `phrase ${text ? text.length : 'empty'}, ${l.speechStart ? 'speech' : 'no speech'} heard`);
  // An empty phrase after speech is usually a /voice message (an error or a limit) on the screen.
  if (!text && l.speechStart) deck.debugLog('voice', `screen: ${screenRows(l.term, true).filter(Boolean).slice(-6).join(' | ')}`);
  text = afterLeftover(text, l.leftover);
  if (text) l.segments.push({ start, end, text });
  // Ctrl+U clears one row of a wrapped prompt, so it repeats until the box is empty; what stays is cut from the next phrase.
  for (let tries = 0; tries < 12; tries++) {
    deck.input(l.id, '\x15');
    await listenWait(300);
    l.leftover = dictatedText(screenRows(l.term)).replace(/[\u2581-\u2588]/g, '').trim();
    if (!l.leftover) break;
  }
}

function stopListener(recordingId) {
  const l = listener;
  if (!l || l.stopping) return voiceSaving;
  l.stopping = true;
  voiceSaving = (async () => {
    await l.starting;
    clearInterval(l.tick);
    if (l.hold && !l.dead) releaseHold(l);
    else clearInterval(l.hold);
    await l.collecting;
    deck.debugLog('voice', `listener stopped: ${l.segments.length} phrases, recording ${recordingId ?? 'none'}${l.dead ? ', dead' : ''}`);
    if (recordingId && l.segments.length) {
      const result = await settle(deck.recorderVoice(recordingId, l.segments));
      if (result?.error) deck.debugLog('voice', `segments failed: ${result.error}`);
    }
    deck.kill(l.id);
    l.stream?.getTracks().forEach((track) => track.stop());
    l.context?.close();
    l.term.dispose();
    if (listener === l) listener = null;
  })();
  return voiceSaving;
}

// Deck Rec's "To chat": the timeline, the audio tracks and the key frames go into the open chat's prompt, unsent.
async function sendRecording(id) {
  const chat = chats.get(activeId);
  if (!id || chat?.state !== 'running') return showUndo(t('recordings.no-chat'), null, true);
  showUndo(t('recordings.sending'), null, true);
  await voiceSaving;
  const status = voiceMode() !== 'off' || recEngine() === 'local' ? await settle(deck.voiceStatus(voiceModel())) : null;
  const local = Boolean(status && !status.error && status.needs === 0);
  onTranscribe = (done, total) => showUndo(t('recordings.transcribing', { done: clock(Math.min(done, total)), total: clock(total) }), null, true);
  const result = await settle(deck.recorderForChat(id, local ? voiceModel() : null, local ? deckRec().language ?? 'auto' : null));
  onTranscribe = null;
  if (result.error) return showUndo(t('recordings.send-failed', { error: result.error }), null, true);
  $('undo-bar').hidden = true;
  if (settingsDialog.open) settingsDialog.close();
  // One readable line: what it is, then the timeline and the key frames it lists.
  const [timeline, ...frames] = result.files;
  const said = result.transcript ? 'Timeline and what was said' : 'Timeline (no speech transcript)';
  if (chat.state === 'running') {
    chat.term.paste(`Screen recording from ${result.recorded} (${result.length}). ${said}: ${attachment(timeline)} ${(result.audio || []).map((file) => `Audio track (WAV): "${file}" `).join('')}Key frames, in order: ${frames.map(attachment).join(' ')} `);
    chat.term.focus();
  }
  if (!result.transcript) showUndo(t('recordings.no-transcript'), null, true);
}
$('sort-restore').onclick = () => {
  deck.restoreTitles();
  sortStatus(t('sort.restore.done'));
};
function lockSortDialog(locked) {
  sorting = locked;
  sortDialog.closedBy = locked ? 'none' : 'any';
  for (const control of sortDialog.querySelector('form').elements) control.disabled = locked;
  $('sort-run').setAttribute('aria-busy', locked);
}

// The default run: topics, titles and workspaces from folders, git remotes and title words. Nothing leaves the computer.
$('sort-code-run').onclick = async () => {
  lockSortDialog(true);
  sortStatus(t('sort.code.working'));
  setSessionView('topics');
  const result = await deck.runTopicsCode({ ...sortOptions(), nest: $('sort-nest').checked }).catch((error) => ({ error: error.message }));
  lockSortDialog(false);
  if (result.error) {
    sortStatus(result.error, true);
    drawSortEstimate();
    return;
  }
  sortStatus('');
  sortDialog.close();
};
$('workspace-code').onclick = async () => {
  lockSortDialog(true);
  sortStatus(t('sort.code.working'));
  const result = await deck.runWorkspacesCode(sortOptions()).catch((error) => ({ error: error.message }));
  lockSortDialog(false);
  sortStatus(result.error ?? t('sort.workspace-code.done'), Boolean(result.error));
  drawSortEstimate();
};

$('sort-run').onclick = async () => {
  lockSortDialog(true);
  const options = sortOptions();
  const { sessions } = await deck.estimateTopics(options);
  const paces = sortPaces();
  trackSort({ expected: (paces[paceKey(options)] ?? 0) * sessions });
  setSessionView('topics');
  let result = await deck.runTopics(options).catch((error) => ({ error: error.message }));
  if (result.ok && sessions) localStorage.setItem('sortPace', JSON.stringify({ ...paces, [paceKey(options)]: (Date.now() - sortRun.started) / sessions }));
  if (result.ok && $('sort-nest').checked) {
    trackSort({ label: t('sort.progress.moving') });
    result = await deck.runWorkspaces(options).catch((error) => ({ error: error.message }));
  }
  trackSort(null);
  lockSortDialog(false);
  if (result.error) {
    sortStatus(result.error, true);
    drawSortEstimate();
    return;
  }
  sortStatus('');
  sortDialog.close();
};
deck.onTopicsProgress((done, total) => {
  if (!sortRun) return;
  Object.assign(sortRun, { done, total });
  drawSortProgress();
});

$('join-run').onclick = async () => {
  lockSortDialog(true);
  sortStatus(t('sort.join.asking'));
  const result = await deck.runJoins(sortOptions()).catch((error) => ({ error: error.message }));
  lockSortDialog(false);
  if (result.error) sortStatus(result.error, true);
  else sortStatus('');
  drawSortEstimate();
};
$('join-undo').onclick = () => {
  deck.clearJoins();
  sortStatus(t('sort.join-undo.done'));
};
$('workspace-undo').onclick = () => {
  deck.clearWorkspaces();
  sortStatus(t('sort.workspace-undo.done'));
};

const startInSessions = async () => startChat(await deck.defaultFolder());
const startInPicked = async () => startChat(await deck.pickFolder());
$('new').onclick = startInSessions;
$('update-badge').onclick = () => openSettings('updates');
$('start').onclick = startInSessions;
$('pick').onclick = startInPicked;
$('settings-open').onclick = () => openSettings();
const newMore = $('new-more');
newMore.onclick = () => {
  if (newMore.ariaExpanded === 'true') return menu.hidePopover();
  const { right, bottom } = newMore.getBoundingClientRect();
  const spaces = spaceNames.map((name) => ({
    label: t('sidebar.new-chat', { label: name }),
    icon: 'workspace',
    run: async () => startChat(spaceFolder(name) ?? await deck.defaultFolder(), undefined, name),
  }));
  openMenu(right, bottom + 4, [
    { label: t('bar.new.label'), run: startInSessions, icon: 'plus' },
    { label: t('menu.new-in-folder'), run: startInPicked, icon: 'folder' },
    ...(spaces.length ? [{ separator: true }, ...spaces] : []),
  ], newMore);
};

// The Tools button in the top bar: Deck Rec and Deck Snap run their usual actions, with the shortcut set in Settings.
const toolsPop = $('tools-pop');
const toolsItems = () => [...toolsPop.querySelectorAll('[role="menuitem"]:not(:disabled)')];
const toolsActions = { rec: toggleRecorder, snap: openSnap };
toolsPop.addEventListener('beforetoggle', (event) => {
  if (event.newState !== 'open') return;
  for (const tool of ['rec', 'snap']) {
    // A tool that is off stays in the menu and opens its settings page, where it is turned on.
    toolsPop.querySelector(`[data-tool="${tool}"]`).dataset.off = String(!(tool === 'rec' ? recorderOn() || recorder.recording : snapOn()));
    toolsPop.querySelector(`[data-tool-keys="${tool}"]`).replaceChildren(...shortcutOf(tool).split('+').map((part) => node('b', '', part === 'Plus' ? '+' : part)));
  }
});
toolsPop.addEventListener('toggle', (event) => {
  $('tools-btn').ariaExpanded = String(event.newState === 'open');
  if (event.newState === 'open') toolsItems()[0].focus();
});
toolsPop.onkeydown = (event) => {
  if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
  event.preventDefault();
  const items = toolsItems();
  items[(items.indexOf(document.activeElement) + (event.key === 'ArrowDown' ? 1 : items.length - 1)) % items.length].focus();
};
toolsPop.onclick = (event) => {
  const item = event.target.closest('[data-tool]');
  if (!item) return;
  toolsPop.hidePopover();
  if (item.dataset.off === 'true') {
    openSettings('tools').then(() => document.querySelector(`#settings-dialog .tab--sub[data-section="tools"][data-sub="${item.dataset.tool}"]`).click());
    return;
  }
  toolsActions[item.dataset.tool]();
};
$('tools-manage').onclick = () => {
  toolsPop.hidePopover();
  openSettings('tools');
};
let tasksLoad = 0;
// Every delegate job, from any chat: how many each account took today and in all, newest first.
async function openTasks() {
  const load = ++tasksLoad;
  const summary = $('tasks-summary');
  $('tasks-list').replaceChildren();
  $('tasks-retry').hidden = true;
  summary.classList.remove('empty');
  summary.classList.add('is-loading');
  summary.textContent = t('tasks.loading');
  const tasks = await deck.allTasks().catch(() => null);
  if (load !== tasksLoad || !settingsDialog.open) return;
  summary.classList.remove('is-loading');
  if (!tasks) {
    summary.classList.add('empty');
    summary.textContent = t('tasks.error');
    $('tasks-retry').hidden = false;
    return;
  }
  const delegated = tasks.filter((task) => !isLocal(task));
  const local = tasks.filter((task) => isLocal(task));
  const today = new Date().toDateString();
  const counts = new Map();
  for (const task of delegated) {
    const name = taskAccount(task) || t('tasks.unknown');
    const count = counts.get(name) ?? { all: 0, today: 0 };
    count.all += 1;
    if (task.updatedAt && new Date(task.updatedAt).toDateString() === today) count.today += 1;
    counts.set(name, count);
  }
  const todayTotal = [...counts.values()].reduce((sum, count) => sum + count.today, 0);
  const byAccount = [...counts].sort((a, b) => b[1].all - a[1].all).map(([name, count]) => {
    const account = tp('tasks.account-count', count.all, { name });
    return count.today ? tp('tasks.account-today', count.today, { account }) : account;
  });
  summary.classList.toggle('empty', !delegated.length);
  if (delegated.length) {
    const today = tp('tasks.today', todayTotal);
    const total = tp('tasks.summary', delegated.length, { today, accounts: byAccount.join(' · ') });
    summary.textContent = local.length ? tp('tasks.summary-local', local.length, { total }) : total;
  } else {
    summary.textContent = t('tasks.empty');
  }
  const rows = delegated.map((task) => taskRow(task));
  if (local.length) {
    const fold = node('details', 'sec tasks__local');
    const summary = document.createElement('summary');
    summary.append(tp('tasks.local-heading', local.length), ' ', node('span', 'sec__sum', String(local.length)), disclosure());
    fold.append(summary, ...local.map((task) => taskRow(task)));
    rows.push(fold);
  }
  $('tasks-list').replaceChildren(...rows);
}
$('tasks-retry').onclick = openTasks;
let updateCheck;
let updatesBusy = false;
// Force skips the 10 minutes the backend reuses GitHub's answers for.
function checkUpdates(force = false) {
  return updateCheck ??= deck.checkUpdates(force).then((found) => {
    deckUpdateAvailable = Boolean(found?.local || found?.remote || found?.frugalLatest?.newer);
    drawUpdateBadge();
    noticeUpdate(found);
    return found;
  }, (error) => {
    deckUpdateAvailable = false;
    drawUpdateBadge();
    throw error;
  }).finally(() => { updateCheck = null; });
}
function pollUpdates() {
  checkUpdates().catch(() => {});
}

function lockUpdates(button, locked) {
  updatesBusy = locked;
  for (const control of document.querySelectorAll('#settings-updates button, #settings-claude-code button')) control.disabled = locked;
  button.disabled = locked;
  if (locked) button.setAttribute('aria-busy', 'true');
  else button.removeAttribute('aria-busy');
}

function drawUpdateBadge() {
  $('update-badge').hidden = !topBarOn('update') || !(deckUpdateAvailable || notifications.has(CLAUDE_UPDATE_NOTICE) || claudeUpdateWithoutNotice);
}

// Settings > Tools > Top bar: which of the top bar's buttons may show. Settings is always there; the notices and update
// buttons also wait until there is something to show.
const topBarOn = (name) => localStorage.getItem(`topBar.${name}`) !== 'false';
function drawTopBar() {
  $('new').closest('.split').hidden = !topBarOn('new');
  $('notices-open').hidden = !topBarOn('notices') || !notices.length;
  drawUpdateBadge();
}
function drawTopBarSettings() {
  for (const name of ['new', 'notices', 'update']) $(`settings-topbar-${name}`).checked = topBarOn(name);
}
// Sign-in notices is the plugin's notices.global setting, saved with the other Frugal rows.
for (const name of ['new', 'update']) {
  $(`settings-topbar-${name}`).onchange = (event) => {
    localStorage.setItem(`topBar.${name}`, event.target.checked);
    drawTopBar();
  };
}
$('new').closest('.split').hidden = !topBarOn('new');

function newerClaude(version, previous) {
  if (!version || !previous || version === previous) return false;
  const parts = (text) => text.split('+', 1)[0].split(/-(.*)/, 2);
  const [release, prerelease] = parts(version);
  const [oldRelease, oldPrerelease] = parts(previous);
  const compare = (left, right) => {
    const a = left.split('.');
    const b = right.split('.');
    for (let i = 0; i < Math.min(a.length, b.length); i++) {
      if (a[i] === b[i]) continue;
      const an = /^[0-9]+$/.test(a[i]);
      const bn = /^[0-9]+$/.test(b[i]);
      if (an && bn) return BigInt(a[i]) > BigInt(b[i]);
      if (an !== bn) return bn;
      return a[i] > b[i];
    }
    return a.length > b.length;
  };
  if (release !== oldRelease) return compare(release, oldRelease);
  if (!prerelease || !oldPrerelease) return !prerelease && Boolean(oldPrerelease);
  return compare(prerelease, oldPrerelease);
}

function olderClaudeChats() {
  return [...chats.values()].filter((chat) => ['starting', 'running'].includes(chat.state) && newerClaude(claudeVersion, chat.claudeVersion));
}

function drawClaudeRestarts() {
  const open = olderClaudeChats();
  const counts = new Map();
  for (const chat of open) counts.set(chat.claudeVersion, (counts.get(chat.claudeVersion) ?? 0) + 1);
  const lines = [...counts].map(([old, count]) => tp('update.claude.warning', count, { version: claudeVersion, old }));
  const warning = $('update-claude-warnings');
  if (warning.textContent !== lines.join('')) warning.replaceChildren(...lines.map((line) => node('p', 'row__warn', line)));
  warning.hidden = !open.length;
  $('update-claude-restart').hidden = !open.length;
  if (open.length) claudeHadOldChats = true;
  else if (claudeHadOldChats) {
    claudeHadOldChats = false;
    claudeUpdateWithoutNotice = false;
    notifications.closeKey(CLAUDE_UPDATE_NOTICE);
    drawUpdateBadge();
  }
}

function recordClaudeVersion(version, beforeUpdate) {
  claudeVersion = version;
  const hint = $('update-claude-hint');
  delete hint.dataset.i18n;
  hint.classList.remove('is-loading');
  hint.textContent = t('update.claude.hint', { version });
  $('update-claude-retry').hidden = true;
  drawClaudeRestarts();
  const seen = localStorage.getItem(CLAUDE_LAST_SEEN);
  const previous = seen ?? beforeUpdate;
  const updated = newerClaude(version, previous);
  if (!seen || updated) {
    localStorage.setItem(CLAUDE_LAST_SEEN, version);
    if (updated) {
      const shown = notify({
        key: CLAUDE_UPDATE_NOTICE,
        kind: 'update',
        tone: 'ok',
        sticky: true,
        title: t('update.claude.updated-title', { version }),
        actions: [{ label: t('update.restart.action'), keep: true, run: (button) => restartChats(button, true) }],
      });
      claudeUpdateWithoutNotice = shown === null && olderClaudeChats().length > 0;
      drawUpdateBadge();
    }
  }
}

let claudeCheck, claudeCheckedAt;
let claudeUpdating = false;
function checkClaudeVersion() {
  if (claudeUpdating || claudeCheck) return claudeCheck;
  claudeCheckedAt = Date.now();
  return claudeCheck = deck.claudeVersion().then(recordClaudeVersion, (error) => {
    const hint = $('update-claude-hint');
    delete hint.dataset.i18n;
    hint.classList.remove('is-loading');
    hint.textContent = t('update.claude.check-error', { error: error || t('notify.failed.no-reason') });
    $('update-claude-retry').hidden = false;
  }).finally(() => { claudeCheck = null; });
}
function pollClaudeVersion() {
  if (!claudeCheckedAt || Date.now() - claudeCheckedAt >= 60_000) checkClaudeVersion();
}

function claudeUpdateStatus(message) {
  const status = $('update-claude-status');
  status.textContent = message;
  status.hidden = !message;
}

$('update-claude-retry').onclick = checkClaudeVersion;
$('update-claude-restart').onclick = (event) => restartChats(event.currentTarget, true);
$('update-claude-now').onclick = async (event) => {
  const button = event.currentTarget;
  claudeUpdating = true;
  lockUpdates(button, true);
  claudeUpdateStatus(t('update.claude.updating'));
  try {
    await claudeCheck;
    const { previous, version } = await deck.updateClaude();
    const changed = version !== (previous ?? claudeVersion) && Boolean(previous ?? claudeVersion);
    recordClaudeVersion(version, previous);
    claudeUpdateStatus(changed ? t('update.claude.updated', { version }) : t('update.current'));
  } catch (error) {
    claudeUpdateStatus(t('update.claude.error', { error: error || t('notify.failed.no-reason') }));
  } finally {
    claudeUpdating = false;
    lockUpdates(button, false);
  }
};

// Installing closes the Deck, its chats with it, and the installer opens it again.
async function installUpdate(source, button) {
  lockUpdates(button, true);
  const status = $('update-status');
  status.textContent = '';
  try {
    const file = source ?? await deck.pickInstaller();
    if (!file) return;
    status.textContent = t('update.installing');
    await deck.installUpdate(file);
  } catch (error) {
    status.textContent = t('update.install-error', { error });
  } finally {
    lockUpdates(button, false);
  }
}

function updateButton(label, run, { tip, style } = {}) {
  const button = node('button', style ? `btn ${style}` : 'btn', label);
  button.type = 'button';
  button.disabled = updatesBusy;
  if (tip) button.dataset.tip = tip;
  button.onclick = () => run(button);
  return button;
}

// A version, or a notice, as one Settings row: text left, controls right.
function updateRow(label, number, hint, { tone, detail } = {}) {
  const row = node('div', 'row');
  const text = node('div', 'row__text');
  const title = node('span', 'row__label', label);
  if (number) title.append(' ', node('span', 'ver', number));
  text.append(title);
  if (hint) {
    const line = node('p', 'row__hint');
    line.append(tone ? node('span', `dot dot--${tone}`, hint) : hint);
    text.append(line);
  }
  if (detail) text.append(node('p', 'row__hint row__meta', String(detail)));
  const controls = node('div', 'row__ctl');
  row.append(text, controls);
  return { row, controls };
}

function updateRetry(text, error) {
  const state = node('div', 'empty');
  const message = node('p', 'settings__hint row__meta', text);
  message.setAttribute('role', 'status');
  state.append(message);
  if (error) state.append(node('p', 'settings__hint row__meta', error));
  state.append(updateButton(t('common.retry'), (button) => loadUpdates(true, button)));
  return state;
}

// The menu ends at its button's right edge, and opens above it when it would leave the window.
function updateMenu(label, items) {
  const button = updateButton('', () => {
    const anchor = button.getBoundingClientRect();
    openMenu(anchor.right, anchor.bottom + 4, items(button), button);
    menu.style.left = `${Math.max(8, anchor.right - menu.offsetWidth)}px`;
    if (anchor.bottom + 4 + menu.offsetHeight > innerHeight - 8) menu.style.top = `${anchor.top - menu.offsetHeight - 4}px`;
  }, { tip: t('settings.updates.menu.tip'), style: 'btn--icon btn--ghost' });
  button.append(icon('more'));
  button.setAttribute('aria-label', t('settings.updates.menu.label', { label }));
  button.setAttribute('aria-haspopup', 'menu');
  button.ariaExpanded = 'false';
  return button;
}

// A row with the shape of the loaded one, so the card keeps its size while the check runs.
function updateLoading(label) {
  const { row } = updateRow(label, null, t('update.checking'));
  row.classList.add('row--loading');
  row.querySelector('.row__hint').classList.add('is-loading');
  row.querySelector('.row__text').setAttribute('role', 'status');
  return row;
}

// Rows from an earlier check stay while the next one runs; a loading or error state is replaced with a fade.
function showUpdateRow(list, row) {
  const settling = Boolean(list.querySelector('.row--loading, .empty'));
  list.replaceChildren(row);
  if (settling) row.classList.add('fade-in');
}

// The Deck checks GitHub releases and this exe's build folder. Frugal checks the source Claude Code records.
let updatesRevision = 0;
async function loadUpdates(force = false, button = null) {
  const deckList = $('update-deck-list');
  const pluginList = $('update-plugin-list');
  const revision = ++updatesRevision;
  if (button) {
    button.disabled = true;
    button.setAttribute('aria-busy', 'true');
  }
  if (!deckList.querySelector('.row')) deckList.replaceChildren(updateLoading(t('update.deck.label')));
  if (!pluginList.querySelector('.row')) pluginList.replaceChildren(updateLoading(t('update.plugin.label')));
  let found, failure;
  try {
    // An update can finish while a background check still holds the previous version.
    if (updatesBusy) await updateCheck?.catch(() => {});
    found = await checkUpdates(force);
  } catch (error) {
    failure = error?.message ?? error;
  }
  if (revision !== updatesRevision) return;
  if (!found?.version) {
    deckList.replaceChildren(updateRetry(t('update.check-error'), failure));
    pluginList.replaceChildren();
    return;
  }
  const { version, local, remote, error, buildFolder, frugal, frugalSource, frugalLatest, folder, frugalFolder, checkedAge } = found;
  const releases = 'https://github.com/frugal-hq/deck/releases';
  // A local build always shows, as it is the newest thing on a computer that builds the Deck; everyone else has no build folder and gets GitHub releases.
  const sourceToInstall = local?.path ?? remote?.url;
  const failed = !local && error != null && !remote;
  const deckHint = local ? t('update.local.build', { date: new Date(local.built).toLocaleString() })
    : remote ? t(remote.url ? 'update.ready' : 'update.github.no-installer', { version: remote.version })
      : failed ? t('update.github.check-error') : t('update.current');
  const deckRow = updateRow(t('update.deck.label'), version, deckHint, { tone: sourceToInstall ? 'ok' : failed ? 'bad' : null, detail: failed ? error : null });
  if (sourceToInstall || remote?.page) deckRow.controls.append(updateButton(t('settings.updates.whats-new'), () => deck.openLink(remote?.page ?? releases), { style: 'btn--ghost' }));
  if (sourceToInstall) {
    deckRow.controls.append(updateButton(t('update.restart-and-update'), (button) => installUpdate(sourceToInstall, button), { tip: t('update.install-tip'), style: 'btn--accent' }));
  } else {
    deckRow.controls.append(updateButton(failed ? t('common.retry') : t('update.check-now'), (button) => loadUpdates(true, button)));
  }
  deckRow.controls.append(updateMenu(t('update.deck.label'), (button) => [
    ...(buildFolder ? [{ label: t('recordings.reveal'), tip: buildFolder, run: () => deck.openLink(buildFolder) }] : folder ? [{ label: t('recordings.reveal'), run: () => deck.openLink(folder) }] : []),
    { label: t('settings.updates.menu.github'), run: () => deck.openLink('https://github.com/frugal-hq/deck') },
    { label: t('settings.updates.menu.history'), run: () => deck.openLink(releases) },
    { label: t('settings.updates.menu.copy-version'), run: () => navigator.clipboard.writeText(version).then(
      () => { $('update-status').textContent = t('settings.debug.copied'); },
      (reason) => { $('update-status').textContent = String(reason); },
    ) },
    { separator: true },
    { label: t('update.file.label'), tip: t('update.file.tip'), run: () => installUpdate(null, button) },
  ]));
  showUpdateRow(deckList, deckRow.row);

  const { version: latest, newer, dirty } = frugalLatest ?? {};
  const pluginHint = !frugal ? t('update.plugin.not-installed')
    : dirty ? t('update.plugin.dirty')
      : newer ? t('update.ready', { version: latest })
        : latest ? t('update.checked', { when: ago(checkedAge ?? 0, currentLanguage()) })
          : t('update.plugin.unknown-version');
  const plugin = updateRow(t('update.plugin.label'), frugal, pluginHint, { tone: frugal && newer && !dirty ? 'ok' : null, detail: frugal && dirty ? t('update.plugin.dirty-tip') : null });
  // The Deck gets the primary action when both have an update to install.
  if (!frugal) plugin.controls.append(updateButton(t('common.install'), (button) => setFrugalSource(true, button), { tip: t('update.plugin.install-tip') }));
  else if (newer && !dirty) plugin.controls.append(updateButton(t('update.plugin.update'), updateFrugal, { tip: t('update.plugin.update-tip'), style: sourceToInstall ? '' : 'btn--accent' }));
  const fromFolder = frugalSource?.source === 'directory';
  const source = fromFolder ? frugalSource.path : frugalSource?.repo ?? frugalSource?.url;
  const kind = fromFolder ? t('update.source.folder') : frugalSource?.repo ? 'GitHub' : source ? t('update.source.other-kind') : t('update.source.unknown');
  const sourceTip = [fromFolder ? t('update.source.plugin-github-tip') : t('update.source.folder-tip'), t('update.source.label', { kind }), source].filter(Boolean).join('\n');
  plugin.controls.append(updateButton(t('update.check-now'), (button) => loadUpdates(true, button)), updateMenu(t('update.plugin.label'), (button) => [
    ...(frugalFolder ? [{ label: t('recordings.reveal'), run: () => deck.openLink(frugalFolder) }] : []),
    { label: t('settings.updates.menu.github'), run: () => deck.openLink(`https://github.com/${frugalSource?.repo ?? 'frugal-hq/frugal'}`) },
    ...(frugal ? [{ label: t('setup.reinstall.action'), run: () => reinstallFrugal(button) }] : []),
    { separator: true },
    { label: fromFolder ? t('update.source.use-github') : t('update.source.use-folder'), tip: sourceTip, run: () => setFrugalSource(fromFolder, button) },
  ]));
  showUpdateRow(pluginList, plugin.row);
}

async function setFrugalSource(github, button) {
  lockUpdates(button, true);
  const status = $('update-plugin-status');
  status.textContent = t('update.source.changing');
  try {
    const source = await deck.setFrugalSource(github);
    if (source) await frugalChanged(t('update.source.changed', { source }));
    else status.textContent = '';
  } catch (error) {
    status.textContent = t('update.source.error', { error });
  } finally {
    lockUpdates(button, false);
  }
}

// New chats load the new frugal; open ones keep the copy they started with until they restart.
async function frugalChanged(text) {
  await loadUpdates();
  const open = restartable();
  $('update-plugin-status').textContent = open.length ? t('update.plugin.load-on-restart', { text }) : t('update.plugin.load-on-start', { text });
  const restart = $('update-plugin-restart');
  restart.replaceChildren();
  if (!open.length) return;
  const notice = updateRow(tp('update.restart.previous', open.length));
  notice.controls.append(updateButton(t('update.restart.action'), restartChats, { tip: t('update.restart.tip') }));
  restart.append(notice.row);
}
async function restartChats(button, claude = false) {
  if (updatesBusy) return;
  const open = restartable();
  if (claude) {
    const older = olderClaudeChats();
    if (!older.length) notifications.closeKey(CLAUDE_UPDATE_NOTICE);
    if (!open.some((chat) => older.includes(chat))) return;
  }
  lockUpdates(button, true);
  try {
    const busy = await busyChats(open);
    let restarting = open;
    if (busy.length) {
      const choice = await askBusy(busy, busy.length < open.length, {
        title: t('update.restart.title'),
        message: t('update.restart.message'),
        cancel: t('update.restart.cancel-tip'),
        idle: [t('update.restart.idle'), t(claude ? 'update.claude.idle-tip' : 'update.restart.idle-tip')],
        all: [t('update.restart.all'), t('update.restart.all-tip')],
      });
      if (choice !== 'all' && choice !== 'idle') return;
      if (choice === 'idle') {
        restarting = open.filter((chat) => !busy.includes(chat));
        if (!claude) {
          const labels = busy.map((chat) => chat.name).join(', ');
          deck.activityAdd('states', `Busy chats kept the previous frugal: ${labels}`);
        }
      }
    }
    let restarted = 0;
    let failure;
    for (const chat of restarting) {
      if (claude && (chats.get(chat.id) !== chat || chat.state !== 'running')) continue;
      const result = await switchChat(chat, { id: chat.account }, true);
      if (!claude) continue;
      if (result.error) failure ??= result.error;
      else if (Object.hasOwn(result, 'claudeVersion')) restarted += 1;
      else if (newerClaude(claudeVersion, chat.claudeVersion)) failure ??= t('update.claude.restart-unready');
    }
    if (claude) {
      claudeUpdateStatus(failure || tp('update.restart.done', restarted));
      return;
    }
    $('update-plugin-status').textContent = restarting.length < open.length
      ? tp('update.restart.done-idle', restarting.length)
      : tp('update.restart.done', restarting.length);
    $('update-plugin-restart').replaceChildren();
  } catch (error) {
    if (!claude) throw error;
    claudeUpdateStatus(String(error));
  } finally {
    lockUpdates(button, false);
  }
}
async function reinstallFrugal(button) {
  lockUpdates(button, true);
  const status = $('update-plugin-status');
  status.textContent = t('settings.updates.reinstalling');
  try {
    await deck.reinstallFrugal();
    await frugalChanged(t('settings.updates.reinstalled'));
  } catch (error) {
    status.textContent = t('settings.updates.reinstall-error', { error });
  } finally {
    lockUpdates(button, false);
  }
}
async function updateFrugal(button) {
  lockUpdates(button, true);
  const status = $('update-plugin-status');
  status.textContent = t('update.plugin.updating');
  try {
    const result = await deck.updateFrugal();
    await loadUpdates();
    status.textContent = t('update.plugin.result', { result });
    $('update-plugin-restart').replaceChildren();
  } catch (error) {
    status.textContent = t('update.plugin.error', { error });
  } finally {
    lockUpdates(button, false);
  }
}
// Builds and plugin releases land while the Deck stays open: check each minute and on focus; the backend caches GitHub's answers.
let updatesClock;
function startUpdatesClock() {
  clearInterval(updatesClock);
  if (document.hidden) return;
  pollUpdates();
  updatesClock = setInterval(pollUpdates, 60 * 1000);
}
window.addEventListener('focus', () => {
  if (document.hidden) return;
  pollUpdates();
  pollClaudeVersion();
});
pollClaudeVersion();
setInterval(checkClaudeVersion, 30 * 60_000);
function syncVisibility() {
  document.documentElement.classList.toggle('is-hidden', document.hidden);
  syncNotifyPause();
  startSidebarClock();
  syncAccountClock();
  drawInfo(chats.get(activeId));
  startInfoElapsed();
  startInfoClock();
  syncSortClock();
  syncRecorderClock();
  startUpdatesClock();
  if (!document.hidden) pollClaudeVersion();
  const chat = chats.get(activeId);
  if (chat && !document.hidden) syncSize(chat);
}
document.addEventListener('visibilitychange', syncVisibility);
syncVisibility();
render();
for (const button of document.querySelectorAll('[data-window-action]')) {
  button.onclick = () => deck.windowAction(button.dataset.windowAction);
}
const maximizeButton = document.getElementById('window-maximize');
function drawMaximizeButton(maximized) {
  maximizeButton.setAttribute('aria-label', maximized ? t('common.restore') : t('bar.maximize.label'));
  maximizeButton.dataset.tip = maximized ? t('bar.restore.tip') : t('bar.maximize.tip');
  maximizeButton.querySelector('use').setAttribute('href', maximized ? '#i-window-restore' : '#i-window-maximize');
}
drawMaximizeButton(false);
deck.onMaximized(drawMaximizeButton);
let sidebarUpdates = 0;
let sidebarFrame = 0;
let pendingSidebar;
function queueSidebar(index) {
  if (!currentIndex) return renderSessions(index);
  pendingSidebar = { index, update: sidebarUpdates };
  if (sidebarFrame) return;
  sidebarFrame = requestAnimationFrame(() => {
    sidebarFrame = 0;
    const next = pendingSidebar;
    pendingSidebar = undefined;
    if (next.update === sidebarUpdates && next.index.days === Number(sidebarDays())) renderSessions(next.index);
  });
}
function loadSidebar() {
  const update = ++sidebarUpdates;
  deck.getSessions(Number(sidebarDays())).then((index) => {
    if (update === sidebarUpdates) queueSidebar(index);
  }).catch((error) => {
    if (update === sidebarUpdates) drawIndexStatus({ sessions: [], error: String(error) });
  });
}
deck.onSessionProgress((progress) => {
  if (pendingSidebar?.index.indexing) pendingSidebar.index.progress = progress;
  if (!currentIndex?.indexing) return;
  currentIndex.progress = progress;
  drawIndexStatus(currentIndex);
});
deck.onSessions((index) => {
  if (index.days !== Number(sidebarDays())) return;
  sidebarUpdates++;
  queueSidebar(index);
}).then(loadSidebar, loadSidebar);

// One shared popover for every tip; a shortcut's action name shows the combo set in Settings.
const aimTooltip = initTooltips($('tooltip'), (kbd) => (Object.hasOwn(SHORTCUTS, kbd) ? shortcutOf(kbd) : kbd));
