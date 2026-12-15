// window.deck for the Tauri build: the methods of src/main/preload.js, so the renderer does not change.
// Channel 'group:name-part' is the command group_name_part, its arguments go by their preload names, and an
// event's payload is the array of arguments Electron passed to the callback.
(() => {
  const command = (channel) => channel.replace(/[:-]/g, '_');
  // Debug log (Settings > Debug): with it on, every call but the per-keystroke ones, every event but the meters,
  // and every chat exit add a line through debug.rs. Off, each costs one boolean check.
  let debugOn = false;
  const log = (area, text) => {
    if (debugOn) window.__TAURI__.core.invoke('debug_log', { area, text }).catch(() => {});
  };
  const brief = (value) => {
    try {
      const text = JSON.stringify(value, (key, v) => (key === 'output' ? undefined : key === 'bytes' || key === 'audio' ? `[${v?.length} bytes]` : v)) ?? '';
      return text.length > 300 ? `${text.slice(0, 300)}…` : text;
    } catch {
      return '?';
    }
  };
  const quietCalls = new Set(['chat:input', 'chat:resize', 'perf:suggest', 'ui:save', 'files:thumbnail', 'window:attention', 'debug:set', 'debug:lines', 'debug:clear', 'debug:reveal', 'recorder:state', 'account:set-key', 'higgsfield:set-key']);
  const quietEvents = new Set(['chat:meters', 'debug:line', 'voice:progress', 'topics:progress', 'recorder:transcribe', 'local:pull']);
  // frugal: a call logs when it settles, so one that never returns leaves no line; log the start too if hangs need finding.
  const invoke = (channel, args) => {
    const call = window.__TAURI__.core.invoke(command(channel), args);
    if (!debugOn || channel === 'account:cli' || quietCalls.has(channel)) return call;
    const started = performance.now();
    const took = () => `${channel} ${brief(args)} ${Math.round(performance.now() - started)} ms`;
    call.then((result) => log('call', `${took()}${result?.error ? ` error: ${result.error}` : ''}`), (error) => log('call', `${took()} failed: ${error}`));
    return call;
  };

  // localStorage is mirrored to ~/.frugal-deck/ui.json (window.__deckUi, from main.rs): keys missing here come back from
  // it, so a reinstall or a cleared WebView2 folder keeps the settings, and the installer can preset the language.
  try {
    for (const [key, value] of Object.entries(sessionStorage.getItem('deckUiImported') ? {} : window.__deckUi ?? {})) {
      if (typeof value === 'string' && localStorage.getItem(key) === null) localStorage.setItem(key, value);
    }
  } catch {}
  debugOn = localStorage.getItem('debugLog') === 'true';
  let uiTimer = null;
  let uiPaused = false;
  const saveUi = () => {
    clearTimeout(uiTimer);
    if (uiPaused) return;
    uiTimer = setTimeout(() => invoke('ui:save', { values: { ...localStorage } }).catch((error) => console.warn('ui:save', error)), 500);
  };
  for (const name of ['setItem', 'removeItem', 'clear']) {
    const original = Storage.prototype[name];
    Storage.prototype[name] = function (...args) {
      original.apply(this, args);
      if (this === window.localStorage) saveUi();
    };
  }
  saveUi();
  const send = (channel, args) => {
    invoke(channel, args).catch((error) => console.warn(channel, error));
  };
  const on = (channel, callback) => window.__TAURI__.event.listen(channel, (event) => {
    if (debugOn && !quietEvents.has(channel)) log('event', `${channel} ${brief(event.payload)}`);
    callback(...event.payload);
  });
  // A chat's output and exit come on its own channel, in order: a string is output, {exit} the exit code.
  const dataCallbacks = [];
  const exitCallbacks = [];
  const output = (id) => {
    const channel = new window.__TAURI__.core.Channel();
    channel.onmessage = (message) => {
      if (typeof message === 'string') for (const callback of dataCallbacks) callback(id, message);
      else {
        log('chat', `${id}: exit ${message.exit} reached the renderer`);
        for (const callback of exitCallbacks) callback(id, message.exit);
      }
    };
    return channel;
  };

  // WebView2 gives File objects no path: a drop is held, its files go to the host (os.rs serve_drop_paths), and the
  // drop is dispatched again with the paths it answers, which pathForFile then reads.
  const dropPaths = new Map();
  const fileKey = (file) => `${file.name}\0${file.size}\0${file.lastModified}`;
  let held = null;
  const release = (paths) => {
    const { target, files, init } = held;
    held = null;
    dropPaths.clear();
    const dataTransfer = new DataTransfer();
    files.forEach((file, i) => {
      if (typeof paths[i] === 'string') dropPaths.set(fileKey(file), paths[i]);
      dataTransfer.items.add(file);
    });
    target.dispatchEvent(new DragEvent('drop', { ...init, dataTransfer }));
  };
  window.addEventListener('drop', (event) => {
    if (!event.isTrusted || !event.dataTransfer?.files.length || !window.chrome?.webview) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    const files = [...event.dataTransfer.files];
    held = { target: event.target, files, init: { bubbles: true, cancelable: true, composed: true, clientX: event.clientX, clientY: event.clientY } };
    try {
      window.chrome.webview.postMessageWithAdditionalObjects('deck:drop', files);
    } catch {
      // A file not on disk (an image dragged from a browser) is refused; like Electron, it gets no path.
      release([]);
    }
  }, true);
  window.chrome?.webview?.addEventListener('message', ({ data }) => {
    if (held && Array.isArray(data?.dropped)) release(data.dropped);
  });

  window.deck = {
    pauseUiSave() {
      clearTimeout(uiTimer);
      uiPaused = true;
      return (values) => {
        try {
          if (values) {
            sessionStorage.setItem('deckUiImported', 'true');
            localStorage.clear();
            for (const [key, value] of Object.entries(values)) {
              if (typeof value === 'string') localStorage.setItem(key, value);
            }
          }
        } finally {
          uiPaused = false;
          saveUi();
        }
      };
    },
    pickFolder: () => invoke('folder:pick'),
    pickFiles: () => invoke('files:pick'),
    cleanInventory: () => invoke('inventory'),
    cleanApply: (actions) => invoke('consolidate', { actions }),
    onCleanProgress: (callback) => on('consolidate:progress', callback),
    cleanUpdate: (names) => invoke('plugins_update', { names }),
    // frugal: a pasted file has a path only if it was dropped before; savePasted copies pasted images.
    pathForFile: (file) => dropPaths.get(fileKey(file)) ?? '',
    thumbnail: (file) => invoke('files:thumbnail', { file }),
    savePasted: (bytes, type) => invoke('files:save-pasted', { bytes: Array.from(bytes), kind: type }),
    defaultFolder: () => invoke('folder:default'),
    estimateTopics: (options) => invoke('topics:estimate', { options }),
    runTopics: (options) => invoke('topics:run', { options }),
    runTopicsCode: (options) => invoke('topics:run-code', { options }),
    restoreTitles: () => send('topics:restore-titles'),
    onTopicsProgress: (callback) => on('topics:progress', callback),
    start: (options) => invoke('chat:start', { options, output: output(options.id) }),
    listen: (id) => invoke('chat:listen', { id, output: output(id) }),
    subagents: (id, cwd) => invoke('chat:subagents', { id, cwd }),
    commands: (id, cwd) => invoke('chat:commands', { id, cwd }),
    processes: (id) => invoke('chat:processes', { id }),
    processKill: (id, pid, startedMs) => invoke('chat:process-kill', { id, pid, startedMs }),
    perfGet: () => invoke('perf:get'),
    perfSet: (mode, custom) => invoke('perf:set', { mode, custom }),
    perfSetScope: (scope) => invoke('perf:set-scope', { scope }),
    perfSetIdle: (minutes) => invoke('perf:set-idle', { minutes }),
    perfMachine: () => invoke('perf:machine'),
    perfProfile: () => invoke('perf:profile'),
    perfSuggest: (profile) => invoke('perf:suggest', { profile }),
    allTasks: () => invoke('tasks:all'),
    recordedSessions: () => invoke('chat:recorded-sessions'),
    input: (id, data) => send('chat:input', { id, data }),
    resize: (id, cols, rows) => send('chat:resize', { id, cols, rows }),
    kill: (id) => send('chat:kill', { id }),
    onData: (callback) => dataCallbacks.push(callback),
    onEdit: (callback) => on('chat:edit', callback),
    onOpen: (callback) => on('chat:open', callback),
    saveEdit: (id, text) => send('chat:save-edit', { id, text }),
    onExit: (callback) => exitCallbacks.push(callback),
    onMeters: (callback) => on('chat:meters', callback),
    onRestarting: (callback) => on('chat:restarting', callback),
    onTurnEnd: (callback) => on('chat:turn-end', callback),
    onHandoff: (callback) => on('chat:handoff', callback),
    setDebug: (on) => {
      debugOn = on;
      send('debug:set', { on });
    },
    debugLines: () => invoke('debug:lines'),
    activityList: () => invoke('activity:list'),
    activityAdd: (kind, text) => send('activity:add', { kind, text }),
    debugClear: () => send('debug:clear'),
    debugReveal: () => send('debug:reveal'),
    debugLog: log,
    onDebugLine: (callback) => on('debug:line', callback),
    onActivity: (callback) => on('activity', callback),
    onPluginsChanged: (callback) => on('plugins:changed', callback),
    continueIn: (options) => invoke('chat:continue', { options, output: output(options.id) }),
    switchAccount: (options) => invoke('chat:switch-account', { options, output: output(options.id) }),
    setLanguage: (language) => invoke('i18n:language', { language }),
    setVoiceMode: (mode) => send('voice:mode', { mode }),
    setPermissions: (mic, clipboard) => send('permissions:set', { mic, clipboard }),
    voiceStatus: (model) => invoke('voice:status', { model }),
    voicePrepare: (model) => invoke('voice:prepare', { model }),
    voiceTranscribe: (options) => invoke('voice:transcribe', { options: { ...options, audio: options?.audio instanceof ArrayBuffer ? Array.from(new Uint8Array(options.audio)) : options?.audio } }),
    onVoiceProgress: (callback) => on('voice:progress', callback),
    recorderSources: () => invoke('recorder:sources'),
    recorderSnapshot: (monitor) => invoke('recorder:snapshot', { monitor }),
    recorderStart: (options) => invoke('recorder:start', { options }),
    recorderStop: () => invoke('recorder:stop'),
    recorderState: () => invoke('recorder:state'),
    onRecorderState: (callback) => on('recorder:state', callback),
    onRecorderTranscribe: (callback) => on('recorder:transcribe', callback),
    recorderList: () => invoke('recorder:list'),
    recorderDelete: (id) => invoke('recorder:delete', { id }),
    recorderReveal: (id) => send('recorder:reveal', { id }),
    recorderForChat: (id, model, language) => invoke('recorder:for-chat', { id, model, language }),
    recorderVoice: (id, segments) => invoke('recorder:voice', { id, segments }),
    setAttention: (count) => send('window:attention', { count }),
    login: (options) => invoke('accounts:login', { options, output: output(options.id) }),
    accountCli: (args, stdin = null) => invoke('account:cli', { args, stdin }),
    accountOpenrouterSignIn: (id, model) => invoke('account:openrouter-sign-in', { id, model }),
    accountOpenrouterCancel: () => invoke('account:openrouter-cancel', {}),
    accountNotices: (action, id = null, session = null) => invoke('account:notices', { action, id, session }),
    frugalSettingsList: (folder = null) => invoke('frugal:settings-list', { folder }),
    frugalSettingsSet: (key, value, folder = null) => invoke('frugal:settings-set', { key, value, folder }),
    installCli: (kind) => invoke('install:cli', { kind }),
    opencodeModels: (refresh) => invoke('opencode:models', { refresh }),
    setAccountModels: (id, models) => invoke('account:set-models', { id, models }),
    onAccountCliLine: (callback) => on('account-cli-line', callback),
    onAccountLoginFinished: (callback) => on('account-login-finished', callback),
    logout: (id) => invoke('accounts:logout', { id }),
    removeAccount: (id) => invoke('accounts:remove', { id }),
    setPrimary: (id) => invoke('accounts:set-primary', { id }),
    getAccounts: () => invoke('accounts:get'),
    accountSetKey: (id, key) => invoke('account:set-key', { id, key }),
    higgsfieldSetKey: (key) => invoke('higgsfield:set-key', { key }),
    higgsfieldDeleteKey: () => invoke('higgsfield:delete-key', {}),
    accountsOrder: () => invoke('accounts:order'),
    setAccountsOrder: (mode, ids) => invoke('accounts:set-order', { mode, ids }),
    mcpList: (scope) => invoke('mcp:list', { scope }),
    pluginsList: () => invoke('plugins:list'),
    pluginsSet: (states) => invoke('plugins:set', { states }),
    pluginsScopeList: (scope) => invoke('plugins:scope-list', { scope }),
    pluginsScopeSet: (scope, off, on) => invoke('plugins:scope-set', { scope, off, on }),
    chatRules: (options) => invoke('chat:rules', options),
    chainRulesList: () => invoke('chain:rules-list'),
    chainRulesSet: (root, diff) => invoke('chain:rules-set', { root, diff }),
    chainRulesRoot: (id) => invoke('chain:rules-root', { id }),
    chainRulesRoots: () => invoke('chain:rules-roots'),
    autoPicksClear: () => invoke('auto:picks-clear'),
    pluginFind: (request) => invoke('plugin:find', { request }),
    pluginInstall: (id) => invoke('plugin:install', { id }),
    recommend: (task) => invoke('recommend', { task }),
    mcpSet: (scope, names, on) => invoke('mcp:set', { scope, names, on }),
    mcpAdd: (server) => invoke('mcp:add', { server }),
    mcpFromPrompt: (prompt) => invoke('mcp:from-prompt', { prompt }),
    mcpLookup: (prompt) => invoke('mcp:lookup', { prompt }),
    mcpRestore: (owner, place, name) => invoke('mcp:restore', { owner, place, name }),
    mcpRemove: (name, deck, scope) => invoke('mcp:remove', { name, deck, scope }),
    mcpDelete: (owner, place, name) => invoke('mcp:delete', { owner, place, name }),
    mcpAccessSet: (changes) => invoke('mcp:access-set', { changes }),
    mcpLogin: (options) => invoke('mcp:login', { options, output: output(options.id) }),
    getRoles: () => invoke('settings:roles'),
    setRoles: (on) => send('settings:set-roles', { on }),
    getMouse: () => invoke('settings:mouse'),
    setMouse: (on) => send('settings:set-mouse', { on }),
    setArchived: (ids, archived) => send('sessions:set-archived', { ids, archived }),
    getKeepTranscripts: () => invoke('settings:keep-transcripts'),
    setKeepTranscripts: (on) => invoke('settings:set-keep-transcripts', { on }),
    getSessionRetention: () => invoke('archive:retention'),
    setSessionRetention: (value) => invoke('archive:set-retention', { value }),
    archiveSize: () => invoke('archive:size'),
    renameAccount: (id, name) => invoke('accounts:rename', { id, name }),
    setAccountCap: (id, field, value) => invoke('accounts:set-cap', { id, field, value }),
    refreshAccounts: () => invoke('accounts:refresh'),
    onAccounts: (callback) => on('accounts:changed', callback),
    getSessions: (days) => invoke('sessions:get', { days }),
    getAllSessions: (ids) => invoke('sessions:all', { ids }),
    importSessions: (ids) => invoke('import:sessions', { ids }),
    searchMessages: (query) => invoke('sessions:search', { query }),
    findMessages: (query) => invoke('sessions:find', { query }),
    searchAi: (options, query) => invoke('search:ai', { options, query }),
    aiModels: () => invoke('ai:models-get'),
    aiModelSet: (feature, model) => invoke('ai:models-set', { feature, model }),
    aiFallbackSet: (on) => invoke('ai:fallback-set', { on }),
    localScan: () => invoke('local:scan'),
    localMachineVerify: (host, kind) => invoke('local:machine-verify', { host, kind }),
    localMachineAdd: (host, kind) => invoke('local:machine-add', { host, kind }),
    localMachineRemove: (kind, addr) => invoke('local:machine-remove', { kind, addr }),
    localMachineRestore: (kind, addr, added) => invoke('local:machine-restore', { kind, addr, added }),
    localModels: (kind, addr) => invoke('local:models-list', { kind, addr }),
    localUseSet: (id, on) => invoke('local:use-set', { id, on }),
    localHfSearch: (query) => invoke('local:hf-search', { query }),
    localHfFiles: (repo) => invoke('local:hf-files', { repo }),
    localRecommended: () => invoke('local:recommended'),
    localPull: (repo, quant) => invoke('local:pull', { repo, quant }),
    localPullCancel: (repo, quant) => invoke('local:pull-cancel', { repo, quant }),
    onLocalPull: (callback) => on('local:pull', callback),
    organize: (id, organization) => send('sessions:organize', { id, organization }),
    setGroup: (id, name) => send('sessions:set-group', { id, name }),
    setWorkspace: (group, workspace) => send('sessions:set-workspace', { group, workspace }),
    setWorkspaceParent: (name, parent) => send('workspaces:set-parent', { name, parent }),
    renameWorkspace: (from, to) => send('workspaces:rename', { from, to }),
    deleteWorkspace: (name) => send('workspaces:delete', { name }),
    renameGroup: (ids, from, to) => send('groups:rename', { ids, from, to }),
    deleteGroup: (ids, group) => send('groups:delete', { ids, group }),
    clearWorkspaces: () => send('workspaces:clear'),
    estimateWorkspaces: () => invoke('workspaces:estimate'),
    runWorkspaces: (options) => invoke('workspaces:run', { options }),
    runWorkspacesCode: (options) => invoke('workspaces:run-code', { options }),
    link: (id, parentId) => send('sessions:link', { id, parentId }),
    sessionTranscript: (id, limit) => invoke('session:transcript', { id, limit }),
    sessionChain: (id) => invoke('sessions:chain', { id }),
    undoLink: () => send('sessions:undo-link'),
    estimateJoins: () => invoke('joins:estimate'),
    runJoins: (options) => invoke('joins:run', { options }),
    clearJoins: () => send('joins:clear'),
    onSessions: (callback) => on('sessions:changed', callback),
    onSessionProgress: (callback) => on('sessions:progress', callback),
    openLink: (url, cwd) => send('link:open', { url, cwd }),
    windowAction: (action) => send('window:action', { action }),
    onMaximized: (callback) => on('window:maximized', callback),
    checkUpdates: (force) => invoke('update:check', { force: Boolean(force) }),
    pickInstaller: () => invoke('update:pick'),
    installUpdate: (source) => invoke('update:install', { source }),
    claudeVersion: () => invoke('update:claude-version'),
    updateClaude: () => invoke('update:claude'),
    updateFrugal: () => invoke('update:frugal'),
    reinstallFrugal: () => invoke('update:frugal-reinstall'),
    setFrugalSource: (github) => invoke('update:frugal-source', { github }),
  };
})();
