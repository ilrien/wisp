'use strict';
const $ = id => document.getElementById(id);
const element = (tag, text, cls) => {
  const node = document.createElement(tag);
  if (text != null) node.textContent = text;
  if (cls) node.className = cls;
  return node;
};
function button(text, action, label) {
  const node = element('button', text);
  node.type = 'button';
  node.onclick = action;
  if (label) node.setAttribute('aria-label', label);
  return node;
}
function actionButton(text, path, action, hint) {
  const node = button(text, action, hint || text);
  node.classList.add('icon-action');
  node.title = hint || text;
  node.prepend(svgEl('0 0 20 20', 14, 14, [{d:path, fill:'none', stroke:'currentColor', 'stroke-width':1.55, 'stroke-linecap':'round', 'stroke-linejoin':'round'}]));
  return node;
}
function svgEl(viewBox, width, height, paths) {
  const ns = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(ns, 'svg');
  svg.setAttribute('viewBox', viewBox);
  svg.setAttribute('width', String(width));
  svg.setAttribute('height', String(height));
  svg.setAttribute('aria-hidden', 'true');
  for (const spec of paths) {
    const child = document.createElementNS(ns, spec.tag || 'path');
    for (const [k, v] of Object.entries(spec)) {
      if (k !== 'tag') child.setAttribute(k, String(v));
    }
    svg.append(child);
  }
  return svg;
}
function wispAvatar(size) {
  const icon = document.querySelector('.wisp-mark').cloneNode(false);
  icon.width = icon.height = size;
  return icon;
}

const dialog = document.querySelector('dialog');
const input = $('prompt'), panel = $('panel'), mobile = matchMedia('(max-width:760px)');
const token = location.hash.slice(1) || sessionStorage.getItem('wisp.token');
if (token) sessionStorage.setItem('wisp.token', token);
history.replaceState(history.state, '', location.pathname);
const bytes = str => new TextEncoder().encode(str).length;

async function api(path, query = {}, body) {
  const qs = new URLSearchParams(query).toString();
  const url = '/api/v0/' + path + (qs ? '?' + qs : '');
  const response = await fetch(url, {
    headers: {'X-Wisp-Token': token || ''},
    method: body == null ? 'GET' : 'POST',
    body,
    signal: AbortSignal.timeout(10000),
    redirect: 'error'
  });
  const data = await response.json();
  if (!response.ok) {
    const error = new Error(data.error || 'Request failed');
    error.status = response.status;
    throw error;
  }
  return data;
}

let workspace, view, modelsData = null, canvasState = null;
let archived = false, sending = false, approvalBusy = false;

const keyFor = (...parts) => JSON.stringify(['wisp', workspace.root, ...parts]);
const read = (...parts) => JSON.parse(sessionStorage.getItem(keyFor(...parts)) || '{}');
const save = (value, ...parts) => sessionStorage.setItem(keyFor(...parts), JSON.stringify(value));

const prefs = (p, s) => {
  const server = s ? (p.session_prefs?.[s.key] || {}) : (p.prefs || {});
  const local = read('prefs', p.id, s?.key);
  return {...server, ...local};
};

function persistPref(p, s, change) {
  const merged = {...prefs(p, s), ...change};
  save(merged, 'prefs', p.id, s?.key);
  if (s) {
    p.session_prefs = p.session_prefs || {};
    p.session_prefs[s.key] = merged;
  } else {
    p.prefs = merged;
  }
  const query = s ? {project: p.id, key: s.key} : {project: p.id};
  api('prefs', query, JSON.stringify(change)).catch(() => {});
}

const label = (p, s) => prefs(p, s).name || s?.title || p.name;
const draft = v => keyFor('draft', v.p.id, v.s.key);
const pendingModelKey = p => keyFor('selectedModel', p.id, 'new');
const pendingPolicyKey = p => keyFor('selectedPolicy', p.id, 'new');
const direct = p => p.sessions.some(s => s.key === '.');
const isRunning = v => ['running', 'stopping'].includes(v.run.state);

function normalizePolicy(raw) {
  const val = String(raw || '').trim().toLowerCase();
  if (val === 'allow-explicit' || val === 'yolo') return 'allow-explicit';
  if (val === 'deny') return 'deny';
  if (val === 'ask' || val === 'allow') return 'ask';
  return 'allow-explicit';
}

function activeProfile() {
  const list = workspace?.profiles?.items;
  if (!Array.isArray(list) || !list.length) return null;
  return list.find(p => p.id === workspace.profiles.active_id) || list[0];
}

function getPendingPolicy(p) {
  if (!workspace || !p) return 'allow-explicit';
  try {
    const raw = sessionStorage.getItem(pendingPolicyKey(p));
    if (raw) return normalizePolicy(raw);
  } catch {}
  return normalizePolicy(activeProfile()?.approval_policy || 'allow-explicit');
}

function setPendingPolicy(p, policy) {
  if (!workspace || !p) return;
  sessionStorage.setItem(pendingPolicyKey(p), normalizePolicy(policy));
}

function sessionPolicy(v = view) {
  if (!v?.s) return 'allow-explicit';
  if (v.s.key === 'new') return getPendingPolicy(v.p);
  return normalizePolicy(v.s.approval);
}

function profilePolicy() {
  return normalizePolicy(activeProfile()?.approval_policy || 'allow-explicit');
}

function policyMeta(code) {
  switch (code) {
    case 'ask':
      return {
        code: 'ask',
        shortLabel: 'Ask',
        fullLabel: 'Ask (confirm tools)',
        dotCls: 'ask',
        desc: 'Prompts in the approval dock before running cataloged tools.'
      };
    case 'deny':
      return {
        code: 'deny',
        shortLabel: 'Deny',
        fullLabel: 'Deny (tools disabled)',
        dotCls: 'deny',
        desc: 'Refuses cataloged tool execution in this session.'
      };
    default:
      return {
        code: 'allow-explicit',
        shortLabel: 'YOLO',
        fullLabel: 'YOLO (allow-explicit)',
        dotCls: 'done',
        desc: 'Valid cataloged tools run without confirmation (configured deny_tools and --sandbox bounds still apply).'
      };
  }
}

function getPendingModel(p) {
  if (!workspace || !p) return null;
  try {
    const raw = sessionStorage.getItem(pendingModelKey(p));
    if (!raw) return null;
    const parsed = JSON.parse(raw);
    if (parsed && typeof parsed.provider === 'string' && typeof parsed.model === 'string' && parsed.provider && parsed.model) {
      return parsed;
    }
  } catch {}
  return null;
}

function setPendingModel(p, selection) {
  if (!workspace || !p) return;
  if (!selection) sessionStorage.removeItem(pendingModelKey(p));
  else sessionStorage.setItem(pendingModelKey(p), JSON.stringify(selection));
}

function parseProviderModel(raw) {
  if (typeof raw !== 'string') return null;
  const trimmed = raw.trim();
  const slash = trimmed.indexOf('/');
  if (slash <= 0 || slash === trimmed.length - 1) return null;
  const providerRaw = trimmed.slice(0, slash).trim().toLowerCase().replaceAll('-', '_');
  const provider = providerRaw === 'google' ? 'gemini' : providerRaw;
  const modelId = trimmed.slice(slash + 1).trim();
  if (!provider || !modelId || modelId.length > 160 || /\s/.test(modelId) || modelId.startsWith('-')) return null;
  return {provider, model: modelId};
}

function providerShort(id) {
  if (!id) return '';
  if (id === 'openai') return 'ChatGPT';
  if (id === 'gemini' || id === 'google') return 'Gemini';
  if (id === 'anthropic') return 'Claude';
  if (id === 'subq') return 'SubQ';
  if (id === 'openrouter') return 'OpenRouter';
  if (id === 'opencode') return 'OpenCode';
  if (id === 'opencode_go') return 'OpenCode Go';
  if (id === 'vercel_ai_gateway') return 'Vercel';
  if (id === 'kilocode') return 'Kilo Code';
  if (id === 'cline') return 'Cline';
  if (id === 'agnes') return 'Agnes';
  if (id === 'mistral') return 'Mistral';
  if (id === 'qwen_token_plan') return 'Qwen';
  if (id === 'zai') return 'ZAI';
  if (id === 'nvidia') return 'NVIDIA';
  return modelsData?.providers?.find(pr => pr.id === id)?.display_name || id;
}

function findModelInfo(providerId, modelId) {
  const prov = modelsData?.providers?.find(pr => pr.id === providerId);
  if (!prov) return null;
  return prov.models?.find(m => m.id === modelId) || null;
}

function resolvedActiveModel(v = view) {
  if (!workspace) return {mode: 'none', label: 'Local', configured: false, provider: null, model: null, info: null};
  if (workspace.demo) {
    return {
      mode: 'demo',
      label: 'Demo echo',
      pill: 'Demo echo · --demo',
      configured: true,
      provider: null,
      model: null,
      info: null
    };
  }
  const p = v?.p, s = v?.s;
  if (s?.key === 'new') {
    const pending = getPendingModel(p);
    if (pending) {
      const info = findModelInfo(pending.provider, pending.model);
      return {
        mode: 'draft',
        provider: pending.provider,
        model: pending.model,
        label: providerShort(pending.provider) + ' · ' + pending.model,
        pill: providerShort(pending.provider) + ' · ' + pending.model,
        configured: true,
        info
      };
    }
  }
  if (s?.provider && s?.model) {
    const info = findModelInfo(s.provider, s.model);
    return {
      mode: 'session',
      provider: s.provider,
      model: s.model,
      label: providerShort(s.provider) + ' · ' + s.model,
      pill: providerShort(s.provider) + ' · ' + s.model,
      configured: true,
      info
    };
  }
  const parsedDefault = parseProviderModel(p?.prefs?.default_model) ||
    parseProviderModel(activeProfile()?.default_model);
  if (parsedDefault) {
    const info = findModelInfo(parsedDefault.provider, parsedDefault.model);
    return {
      mode: 'project_default',
      provider: parsedDefault.provider,
      model: parsedDefault.model,
      label: providerShort(parsedDefault.provider) + ' · ' + parsedDefault.model,
      pill: providerShort(parsedDefault.provider) + ' · ' + parsedDefault.model,
      configured: true,
      info
    };
  }
  if (modelsData?.active?.provider && modelsData?.active?.model) {
    const a = modelsData.active;
    const info = findModelInfo(a.provider, a.model);
    return {
      mode: a.source,
      provider: a.provider,
      model: a.model,
      label: providerShort(a.provider) + ' · ' + a.model,
      pill: providerShort(a.provider) + ' · ' + a.model,
      configured: Boolean(a.configured),
      info
    };
  }
  const anyReady = modelsData?.providers?.some(pr => pr.configured);
  if (modelsData && (!anyReady || (modelsData.active && modelsData.active.configured === false))) {
    return {
      mode: 'none',
      provider: null,
      model: null,
      label: 'Select model',
      pill: anyReady
        ? (modelsData.active?.note || 'Multiple providers configured; select a model')
        : 'No provider connected · Open model selector to connect ChatGPT, Gemini, Claude, SubQ or Pi',
      configured: false,
      info: null
    };
  }
  return {
    mode: 'default',
    provider: null,
    model: null,
    label: p?.prefs?.default_model || 'Configured default',
    pill: p?.prefs?.default_model || 'Local workspace · Configured default',
    configured: Boolean(anyReady),
    info: null
  };
}

function sessionModelLabel(s, p) {
  if (workspace.demo) return 'Demo echo';
  if (s.provider && s.model) return providerShort(s.provider) + ' · ' + s.model;
  return p?.prefs?.default_model || 'Configured default';
}

function renderModelUI() {
  if (!view) return;
  const active = resolvedActiveModel(view);
  const btn = $('model');
  btn.replaceChildren();
  const dot = element('span', null, 'state-dot ' + (active.configured ? 'done' : 'waiting'));
  btn.append(dot, element('span', active.label));
  if (active.info?.image_input) btn.append(element('span', 'Vision', 'cap-pill teal'));
  if (active.info?.thinking) btn.append(element('span', 'Reasoning', 'cap-pill'));
  btn.append(svgEl('0 0 20 20', 13, 13, [
    {d: 'M5.5 7.5L10 12l4.5-4.5', fill: 'none', stroke: 'currentColor', 'stroke-width': '1.8', 'stroke-linecap': 'round', 'stroke-linejoin': 'round'}
  ]));

  const wp = $('welcome-pill');
  wp.replaceChildren();
  wp.onclick = () => openModelPicker();
  // The card and the pill say the same thing; only one may speak.
  wp.hidden = (active.configured && !workspace.demo) || !$('first-run').hidden;
  wp.title = active.pill;
  wp.append(wispAvatar(16), element('span', workspace.demo ? active.pill :
    modelsData?.providers?.some(pr => pr.configured) ? 'Choose a model to start →' : 'Connect a provider →'));
  firstRun(active);
}

/**
 * The one screen a new install sees, so it says the one thing to do.
 *
 * A chat needs a model before it needs anything else, and the failure
 * mode of a first run is silence: a composer that does nothing with no
 * explanation. The card names the single next action, says what leaves
 * the machine, and points at the file the key is written to — so the
 * first click is informed rather than hopeful.
 */
function firstRun(active) {
  const box = $('first-run');
  if (!box) return;
  const showIt = !active.configured && !workspace.demo && view?.s.key === 'new';
  box.replaceChildren();
  box.hidden = !showIt;
  if (!showIt) return;
  const anyProvider = Boolean(modelsData?.providers?.length);
  box.append(
    element('b', anyProvider ? 'Connect a provider to start' : 'No provider configured yet'),
    element('p', anyProvider
      ? 'Wisp runs locally; the model call is the only thing that leaves this machine, and the key is stored at ~/.config/wisp/credentials.env (mode 0600).'
      : 'Wisp ships the client, not the model. Add a provider key or point one at a local server — nothing else in the app needs the network.', 'meta')
  );
  const actions = element('div', null, 'actions');
  actions.append(button('Choose a provider', () => openModelPicker(), 'Open the model and provider picker'));
  actions.append(button('What runs locally?', () => openAbout()));
  box.append(actions);
  controls();
}

async function refreshModels(v = view) {
  if (!v) return;
  try {
    const query = v.discovering
      ? {project: v.p.id}
      : {project: v.p.id, key: v.s.key, session: v.s.id};
    const data = await api('models', query);
    if (view !== v) return;
    modelsData = data;
    renderModelUI();
    maybeOfferSetup();
  } catch {
    if (view === v) renderModelUI();
  }
}

function notice(message = '', retry) {
  $('status').textContent = message;
  $('status').parentElement.parentElement.classList.toggle('error', Boolean(retry) && view?.run.state !== 'partial');
  $('retry').hidden = !retry;
  $('retry').onclick = retry || null;
}

function openSettings(section, title) {
  toggleMoreMenu(false);
  if (mobile.matches) navigation(false);
  openPanel(title, 'settings');
  for (const link of $('settings-nav').querySelectorAll('button')) {
    if (link.id === section) link.setAttribute('aria-current', 'page');
    else link.removeAttribute('aria-current');
  }
  $('settings-project').textContent = label(view.p) + ' · Trust ' + (view.p.trust || 'undecided') + ' · Default ' + policyMeta(profilePolicy()).shortLabel;
  $('panel-title').focus({preventScroll:true});
}

function openPanel(title, mode = false) {
  dialog.classList.toggle('settings-page', mode === 'settings');
  $('close').setAttribute('aria-label', mode === 'settings' ? 'Back to chat' : 'Close');
  panel.replaceChildren();
  $('panel-title').textContent = title;
  dialog.classList.toggle('wide', mode === true || mode === 'wide');
  dialog.classList.toggle('palette', mode === 'palette');
  dialog.classList.toggle('hub', mode === 'hub');
  dialog.classList.toggle('setup', mode === 'setup');
  panel.scrollTop = 0;
  if (!dialog.open) dialog.showModal();
  dialog.scrollTop = 0;
}
$('close').onclick = () => dialog.close();

function navigation(open) {
  document.body.classList.toggle('collapsed', !open && !mobile.matches);
  document.body.classList.toggle('open', open && mobile.matches);
  $('shade').hidden = !(open && mobile.matches);
  $('rail').inert = mobile.matches && !open;
  $('menu').setAttribute('aria-expanded', String(open));
  document.querySelector('main').inert = mobile.matches && open;
}
mobile.onchange = () => navigation(!mobile.matches);
$('menu').onclick = () => navigation(true);
$('shade').onclick = $('collapse').onclick = () => navigation(false);

function toggleMoreMenu(open) {
  const menu = $('more-menu');
  const btn = $('more');
  if (!menu || !btn) return;
  const next = open === undefined ? menu.hidden : Boolean(open);
  menu.hidden = !next;
  btn.setAttribute('aria-expanded', String(next));
}

document.addEventListener('click', e => {
  const menu = $('more-menu');
  const btn = $('more');
  if (!menu || menu.hidden) return;
  if (!menu.contains(e.target) && (!btn || !btn.contains(e.target))) {
    toggleMoreMenu(false);
  }
});

document.addEventListener('keydown', e => {
  if (dialog.open) return;
  if (e.key === 'Escape') {
    if (!$('more-menu').hidden) { toggleMoreMenu(false); $('more').focus(); return; }
    if (!$('canvas').hidden) { closeCanvas(); return; }
    if (mobile.matches) navigation(false);
  }
  if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') {
    e.preventDefault();
    navigation(true);
    $('search').focus();
  }
});

function stateDotClass(stateText) {
  if (!stateText) return '';
  const lower = stateText.toLowerCase();
  if (lower.includes('running') || lower.includes('stopping')) return 'running';
  if (lower.includes('wait')) return 'waiting';
  if (lower.includes('fail') || lower.includes('error')) return 'failed';
  if (lower.includes('done') || lower.includes('completed')) return 'done';
  return '';
}

function row(p, s, info, active, selectRow) {
  const pref = prefs(p, s);
  const line = element('div', null, active ? 'row active' : 'row');
  const name = label(p, s);
  const btn = document.createElement('button');
  btn.type = 'button';
  btn.onclick = selectRow;
  btn.title = name;
  const titleWrap = element('div', null, 'row-title');
  if (!s && pref.color) {
    const dot = element('span', null, 'dot');
    dot.style.background = pref.color;
    titleWrap.append(dot);
  }
  if (s) {
    const st = stateDotClass(pref.state);
    if (st) titleWrap.append(element('span', null, 'state-dot ' + st));
  }
  const prefix = (pref.pin ? '★ ' : '') + (s ? '' : (pref.icon || '◇') + ' ');
  titleWrap.append(element('span', prefix + name, 'row-title-text'));
  btn.append(titleWrap);
  if (info) btn.append(element('small', info));
  line.append(btn, button('···', () => customize(p, s), 'Manage ' + name));
  return line;
}

function sorted(p) {
  return [...p.sessions].sort((a, b) => Number(!!prefs(p, b).pin) - Number(!!prefs(p, a).pin) || b.modified - a.modified);
}

function openHub() {
  const current = view;
  toggleMoreMenu(false);
  openPanel('Wisp hub', 'hub');
  const visible = workspace.projects.filter(p => p === current.p || !prefs(p).hidden);
  const recent = visible.flatMap(p => p.sessions.filter(s => !prefs(p, s).archived)
    .map(s => ({p, s}))).sort((a, b) => b.s.modified - a.s.modified);
  const banner = element('div', null, 'hub-banner');
  const summary = element('div');
  summary.append(element('small', 'Current project'), element('strong', label(current.p)),
    element('span', current.p.root));
  const resume = button(current.s.key === 'new' ? 'Back to draft' : 'Resume chat', () => {
    dialog.close();
    if (mobile.matches) navigation(false);
    input.focus();
  });
  resume.append(svgEl('0 0 20 20', 16, 16, [{d:'M3 10H17M11 4L17 10L11 16',fill:'none',stroke:'currentColor','stroke-width':1.6}]));
  summary.append(resume);
  banner.append(summary);

  const shortcuts = element('div', null, 'hub-shortcuts');
  const entries = [
    ['New chat', $('new-session').querySelector('svg'), () => { if (!sending) select(current.p, 'new'); }, $('new-session').disabled],
    ['Search chats', 'M14 8.5A5.5 5.5 0 1 1 3 8.5A5.5 5.5 0 1 1 14 8.5M13 13L18 18', () => globalSearch()],
    ['Models', 'M10 2L18 6L10 10L2 6ZM2 10L10 14L18 10M2 14L10 18L18 14', () => openModelPicker()],
    ['Settings', 'M2 6H6M10 6H18M2 14H11M15 14H18M6 4H10V8H6ZM11 12H15V16H11Z', openProfilesAndSettings]
  ];
  for (const [name, path, action, disabled] of entries) {
    const link = button(name, action);
    link.disabled = Boolean(disabled);
    if (disabled) link.title = $('new-session').title;
    link.prepend(typeof path === 'string'
      ? svgEl('0 0 20 20', 18, 18, [{d:path, fill:'none', stroke:'currentColor','stroke-width':1.5}])
      : path.cloneNode(true));
    shortcuts.append(link);
  }
  const lists = element('div', null, 'hub-lists');
  const projects = element('section'), chats = element('section');
  const heading = element('div', null, 'line');
  const create = button('+ New', openCreateProject, 'Create project');
  create.disabled = $('add').disabled;
  heading.append(element('h3', 'Projects'), create);
  projects.append(heading);
  for (const p of visible) {
    const item = button(null, () => select(p, prefs(p).last));
    item.title = p.root;
    if (p === current.p) item.setAttribute('aria-current', 'true');
    item.append(element('span', label(p)), element('small', p.sessions.length + (p.sessions.length === 1 ? ' chat' : ' chats')));
    projects.append(item);
  }
  chats.append(element('h3', 'Recent chats'));
  if (!recent.length) chats.append(element('p', 'Your first chat will appear here.', 'meta'));
  for (const {p, s} of recent.slice(0, 6)) {
    const item = button(null, () => select(p, s.key));
    item.title = label(p, s) + ' · ' + p.root;
    item.append(element('span', label(p, s)), element('small', label(p)));
    chats.append(item);
  }
  lists.append(projects, chats);
  panel.append(banner, shortcuts, lists);
  resume.focus();
}
$('hub').onclick = openHub;

function rail() {
  const {p, s} = view;
  const query = $('search').value.trim().toLowerCase();
  const projectLabel = label(p);
  const prof = activeProfile();
  const profileName = prof?.name || 'Default';
  const profileAccent = (prof?.accent && /^#[0-9a-f]{6}$/i.test(prof.accent)) ? prof.accent : '#14b8c4';
  $('hub').disabled = false;
  $('title').textContent = label(p, s);
  if ($('profile-title')) $('profile-title').textContent = profileName;
  if ($('profile-avatar')) {
    const av = $('profile-avatar');
    av.textContent = (profileName.trim()[0] || projectLabel.trim()[0] || 'E').toUpperCase();
    av.style.borderColor = profileAccent;
    av.style.color = profileAccent;
    av.style.background = profileAccent + '22';
  }
  $('subtitle').textContent = projectLabel + ' · ' + (workspace.demo ? 'Demo' : 'Local') +
    (p.trust ? ' · trust ' + p.trust : '');
  $('subtitle').title = p.root;
  $('subtitle').setAttribute('aria-label', 'Folder: ' + p.root);
  renderModelUI();
  $('new-session').disabled = direct(p) || sending;
  $('new-session').title = direct(p) ? 'Single journal project' : 'Start a new chat';
  $('add').disabled = direct(p) && p.id === '.';
  $('heading').textContent = query ? 'Matches' : archived ? 'Archived chats' : 'Recent chats';
  $('archive').textContent = archived ? 'Recent' : 'Archived';
  $('projects').replaceChildren();
  $('sessions').replaceChildren();

  const projects = [...workspace.projects].sort((a, b) =>
    Number(!!prefs(b).pin) - Number(!!prefs(a).pin) || (prefs(b).visited || 0) - (prefs(a).visited || 0));

  const pinnedRows = [];
  const otherRows = [];

  for (const project of projects) {
    if (prefs(project).hidden && project !== p) continue;
    $('projects').append(row(project, null, '', project === p, () => select(project, prefs(project).last)));
    if (project !== p && !query) continue;
    for (const session of sorted(project)) {
      const pref = prefs(project, session);
      const info = [
        query ? label(project) : '',
        pref.state,
        sessionModelLabel(session, project),
        session.modified ? new Date(session.modified * 1000).toLocaleDateString(undefined, {month: 'short', day: 'numeric'}) : '',
        '#' + (session.high_water ?? '?')
      ].filter(Boolean).join(' · ');
      if (query ? ![label(project, session), session.key, info].join(' ').toLowerCase().includes(query)
          : !!pref.archived !== archived) continue;
      const itemRow = row(project, session, info, project === p && s.key === session.key, () => select(project, session.key));
      if (!query && !archived && pref.pin) pinnedRows.push(itemRow);
      else otherRows.push(itemRow);
    }
  }

  if (pinnedRows.length) {
    $('sessions').append(element('div', 'Pinned', 'group-label'), ...pinnedRows);
    if (otherRows.length) $('sessions').append(element('div', 'Recent', 'group-label'), ...otherRows);
  } else {
    $('sessions').append(...otherRows);
  }

  if (!$('sessions').childElementCount) {
    $('sessions').append(element('small', query ? 'No matching chats' : archived ? 'No archived chats' : 'Your chats will appear here'));
  }
}

$('search').oninput = rail;
$('search').onkeydown = e => {
  if (e.key === 'Enter' && $('search').value.trim()) {
    e.preventDefault();
    globalSearch($('search').value.trim());
  }
};
$('search-all').onclick = () => globalSearch($('search').value.trim());

async function globalSearch(initial = '') {
  openPanel('Search all transcripts', true);
  const form = element('form', null, 'line');
  const box = element('input');
  box.type = 'search';
  box.placeholder = 'Search across project journals…';
  box.value = initial;
  const go = element('button', 'Search');
  go.type = 'submit';
  const results = element('div');
  form.append(box, go);
  panel.append(form, results);
  async function runSearch(q) {
    results.replaceChildren();
    if (!q.trim()) {
      results.append(element('p', 'Enter a phrase to search recorded prompts, replies, and tool output.'));
      return;
    }
    results.append(element('p', 'Searching journals…'));
    try {
      const data = await api('search', {q: q.trim()});
      results.replaceChildren();
      if (!data.hits.length) {
        results.append(element('p', 'No matching transcript entries found.'));
        return;
      }
      if (data.truncated) results.append(element('p', 'Showing bounded first matches (' + data.hits.length + ').'));
      for (const hit of data.hits) {
        const card = element('div', null, 'card');
        card.append(
          element('div', hit.project_name + ' · ' + hit.title + ' · #' + hit.sequence + ' · ' + hit.role, 'meta'),
          element('p', hit.snippet),
          button('Open in conversation', () => {
            const proj = workspace.projects.find(item => item.id === hit.project);
            if (!proj) return;
            dialog.close();
            select(proj, hit.key, 'pushState', hit.sequence);
          })
        );
        results.append(card);
      }
    } catch (err) {
      results.replaceChildren(element('p', err.message));
    }
  }
  form.onsubmit = e => { e.preventDefault(); runSearch(box.value); };
  box.focus();
  if (initial.trim()) runSearch(initial);
}

$('archive').onclick = () => { archived = !archived; $('search').value = ''; rail(); };

function customize(p, s) {
  openSettings('profiles', s ? 'Chat settings' : 'Project settings');
  const pref = prefs(p, s);
  const name = element('input');
  name.type = 'text'; name.maxLength = 90; name.value = label(p, s);
  name.setAttribute('aria-label', 'Display name');
  let defaultModel, noteInput;
  function update(change) {
    persistPref(p, s, change);
    dialog.close();
    rail();
  }
  panel.append(
    element('p', s ? s.key : p.root),
    name,
    button('Rename', () => update({name: name.value.trim()})),
    button(pref.pin ? 'Unpin' : 'Pin', () => update({pin: !pref.pin}))
  );
  if (s) {
    panel.append(button(pref.archived ? 'Restore' : 'Archive', () => update({archived: !pref.archived})));
  } else {
    panel.append(element('h3', 'Project icon'));
    for (const icon of ['◇', '🟢', '🟣', '🔵', '🟠']) panel.append(button(icon, () => update({icon})));
    panel.append(element('h3', 'Project color'));
    for (const [labelText, color] of [['Default', ''], ['Teal', '#20c4ca'], ['Violet', '#b8b5ff'], ['Sky', '#80bfff'], ['Amber', '#ffcb77'], ['Rose', '#ffa7aa']]) {
      const btn = button(labelText, () => update({color}));
      if (color) {
        const dot = element('span', null, 'dot');
        dot.style.background = color;
        btn.prepend(dot);
      }
      panel.append(btn);
    }
    panel.append(element('h3', 'Project defaults'));
    defaultModel = element('input');
    defaultModel.type = 'text'; defaultModel.maxLength = 120;
    defaultModel.placeholder = 'provider/model (e.g. openai/gpt-5.4, gemini/gemini-2.5-pro, anthropic/claude-sonnet-4-6)';
    defaultModel.value = pref.default_model || '';
    const quickRow = element('div');
    if (modelsData?.providers) {
      for (const prov of modelsData.providers.filter(pr => pr.configured)) {
        for (const m of (prov.models || []).slice(0, 2)) {
          quickRow.append(button(prov.id + '/' + m.id, () => { defaultModel.value = prov.id + '/' + m.id; }));
        }
      }
    }
    noteInput = element('input');
    noteInput.type = 'text'; noteInput.maxLength = 240;
    noteInput.placeholder = 'Workspace note';
    noteInput.value = pref.note || '';
    panel.append(
      defaultModel,
      quickRow,
      noteInput,
      button('Save project settings', () => update({
        name: name.value.trim(),
        default_model: defaultModel.value.trim(),
        note: noteInput.value.trim()
      }))
    );
    if (p !== view.p || pref.hidden) panel.append(button(pref.hidden ? 'Show' : 'Hide', () => update({hidden: !pref.hidden})));
  }
  panel.append(element('p', 'Display preferences persist locally in Wisp web state; journals stay untouched.'));
}

$('add').onclick = openCreateProject;
function openCreateProject() {
  openPanel('Create project');
  const name = element('input');
  name.type = 'text'; name.placeholder = 'Folder name'; name.maxLength = 80;
  const result = element('p');
  const create = button('Create folder', async () => {
    create.disabled = true;
    try {
      const {project} = await api('project', {}, name.value.trim());
      await load({project, session: 'new'}, 'pushState');
    } catch (err) { result.textContent = err.message; create.disabled = false; }
  });
  panel.append(element('p', 'Create a new folder under ' + workspace.root), name, create, result);
  name.focus();
}

const THEME_LABELS = {prism: 'Wisp · Signal', dusk: 'Wisp · Signal · Ink', sunset: 'Wisp · Signal · Sunset', eclipse: 'Eclipse', orbit: 'Orbit', quiet: 'Quiet (no artwork)'};

function theme(value) {
  const normalized = Object.hasOwn(THEME_LABELS, value) ? value : 'eclipse';
  for (const style of Object.keys(THEME_LABELS)) document.body.classList.toggle(style, normalized === style);
  sessionStorage.setItem('wisp.theme', normalized);
}
theme(sessionStorage.getItem('wisp.theme') || 'prism');

async function applyActiveProfile(applyDraftDefaults = false, applyOpenSession = false) {
  const prof = activeProfile();
  if (!prof) return;
  theme(prof.theme || 'eclipse');
  if (applyDraftDefaults && view?.p) {
    setPendingPolicy(view.p, prof.approval_policy || 'allow-explicit');
    if (!workspace.demo) {
      const parsed = prof.default_model ? parseProviderModel(prof.default_model) : null;
      setPendingModel(view.p, parsed);
    }
  }
  rail();
  controls();
  if (
    applyOpenSession &&
    view?.s &&
    view.s.key !== 'new' &&
    ['new', 'chat'].includes(view.s.id) &&
    !isRunning(view) &&
    !view.run?.pending_approval
  ) {
    await applySessionPolicy(view, prof.approval_policy || 'allow-explicit');
  }
}

async function mutateProfiles(payload, {applyDraftDefaults = true, applyOpenSession = false} = {}) {
  const updated = await api('profiles', {}, JSON.stringify(payload));
  if (workspace) workspace.profiles = updated;
  await applyActiveProfile(applyDraftDefaults, applyOpenSession);
  return updated;
}

const offeredSetup = new Set();

/**
 * Offer the tool-mode wizard — once, and only when it can matter.
 *
 * A tool mode is a decision about a working chat; a provider is what
 * makes a chat work at all. So with no model configured the first-run
 * card owns the screen, and the wizard waits for the model list to
 * arrive (this runs again from the model refresh) rather than asking
 * how to gate tools for a chat that cannot run.
 */
function maybeOfferSetup() {
  const profile = activeProfile();
  if (!view || workspace.demo || !profile) return;
  if (profile.setup_complete || offeredSetup.has(profile.id)) return;
  if (!resolvedActiveModel(view).configured) return;
  // An explicit policy is a decision already made; the wizard exists to
  // ask for one, so it must not interrupt a chat that has one.
  if (sessionPolicy(view) !== 'allow-explicit') return;
  // Never steal the screen from a running turn or an open dialog.
  if (dialog.open || isRunning(view)) return;
  offeredSetup.add(profile.id);
  openSetupWizard();
}
function openSetupWizard() {
  const profile = activeProfile();
  if (!profile) return;
  openPanel('Choose a tool mode', 'setup');
  const intro = element('p', 'Set permissions for new chats in the ' + profile.name + ' profile. Existing chats keep their settings.', 'meta');
  const cards = element('div', null, 'setup-options');
  const result = element('p', '', 'setup-result');
  result.setAttribute('role', 'status');
  for (const [value, label, copy] of [
    ['allow-explicit', 'Power user · YOLO', 'Run allowed tools immediately, including shell commands and file edits.'],
    ['ask', 'Ask before running', 'Review each tool request and approve or decline it.'],
    ['deny', 'Chat only · Deny', 'Block tool calls. You can still send messages to your model.']
  ]) {
    const option = element('label', null, 'setup-option');
    const radio = element('input');
    radio.type = 'radio';
    radio.name = 'tool-mode';
    radio.value = value;
    radio.checked = normalizePolicy(profile.approval_policy) === value;
    option.append(radio, element('strong', label), element('span', copy));
    cards.append(option);
  }
  const saveMode = button('Save mode', async () => {
    const value = cards.querySelector(':checked').value;
    saveMode.disabled = true;
    for (const radio of cards.querySelectorAll('input')) radio.disabled = true;
    result.textContent = 'Saving…';
    try {
      await mutateProfiles({op:'update', id:profile.id, approval_policy:value}, {applyDraftDefaults:false});
      if (activeProfile()?.id === profile.id) {
        for (const project of workspace.projects) sessionStorage.removeItem(pendingPolicyKey(project));
        controls();
      }
      if (cards.isConnected) dialog.close();
    } catch (err) {
      result.textContent = err.message;
      saveMode.disabled = false;
      for (const radio of cards.querySelectorAll('input')) radio.disabled = false;
    }
  });
  saveMode.id = 'save-mode';
  panel.append(intro, cards,
    element('p', 'Tools run with your account permissions and can change files outside this project. These modes do not sandbox commands.', 'meta'),
    result, saveMode);
  cards.querySelector(':checked').focus({preventScroll:true});
}

const PROFILE_COLORS = [
  ['Teal', '#14b8c4'],
  ['Blue', '#3b82f6'],
  ['Violet', '#8b5cf6'],
  ['Emerald', '#10b981'],
  ['Amber', '#f59e0b'],
  ['Rose', '#f43f5e'],
  ['Slate', '#9ca3af']
];

$('choose-art').onclick = () => {
  openPanel('Welcome artwork');
  const choices = element('div', null, 'art-options');
  const message = element('p', 'Choose artwork for this profile. Your model and permissions stay the same.', 'meta');
  panel.append(message, choices);
  for (const [name, title] of Object.entries(THEME_LABELS)) {
    const option = button(title, async () => {
      const profile = activeProfile();
      if (!profile) return;
      for (const item of choices.children) item.disabled = true;
      try {
        await mutateProfiles({op:'update', id:profile.id, theme:name}, {applyDraftDefaults:false});
        if (choices.isConnected) dialog.close();
      } catch (err) {
        message.textContent = err.message;
        for (const item of choices.children) item.disabled = false;
      }
    });
    option.dataset.theme = name;
    option.setAttribute('aria-pressed',String(activeProfile()?.theme === name));
    choices.append(option);
  }
};

function openProfilesAndSettings() {
  openSettings('profiles', 'Profiles & workspace');
  const data = workspace?.profiles || {active_id: 'default', items: []};
  const prof = activeProfile() || data.items[0];
  panel.append(button('Run setup wizard', openSetupWizard));

  panel.append(element('h3', 'Profiles'));
  const grid = element('div', null, 'profile-grid');
  for (const item of data.items) {
    const isActive = prof && item.id === prof.id;
    const card = element('div', null, isActive ? 'profile-card active' : 'profile-card');
    if (isActive && item.accent) card.style.borderLeftColor = item.accent;
    const head = element('div', null, 'profile-card-head');
    const badge = element('span', (item.name.trim()[0] || 'E').toUpperCase(), 'profile-card-badge');
    if (item.accent) {
      badge.style.borderColor = item.accent;
      badge.style.color = item.accent;
      badge.style.background = item.accent + '22';
    }
    head.append(badge, element('b', item.name));
    const pMeta = policyMeta(item.approval_policy);
    const metaText = [
      THEME_LABELS[item.theme] || 'Eclipse',
      pMeta.shortLabel,
      item.default_model || 'Default model'
    ].join(' · ');
    const action = button(isActive ? 'Active' : 'Switch', async () => {
      if (isActive) return;
      action.disabled = true;
      try {
        await mutateProfiles({op: 'select', id: item.id}, {applyDraftDefaults: true, applyOpenSession: true});
        openProfilesAndSettings();
      } catch (err) {
        statusLine.textContent = err.message;
        action.disabled = false;
      }
    });
    action.disabled = isActive;
    card.append(head, element('div', metaText, 'profile-card-meta'), action);
    grid.append(card);
  }
  panel.append(grid);

  const createRow = element('div', null, 'line');
  const newName = element('input');
  newName.type = 'text';
  newName.placeholder = 'New profile name…';
  newName.maxLength = 60;
  const statusLine = element('small', '');
  const createBtn = button('＋ New profile', async () => {
    const name = newName.value.trim();
    if (!name) {
      statusLine.textContent = 'Enter a profile name first.';
      newName.focus();
      return;
    }
    createBtn.disabled = true;
    try {
      await mutateProfiles({op: 'create', name}, {applyDraftDefaults: true, applyOpenSession: true});
      openProfilesAndSettings();
    } catch (err) {
      statusLine.textContent = err.message;
      createBtn.disabled = false;
    }
  });
  createRow.append(newName, createBtn);
  panel.append(createRow, statusLine);

  if (prof) {
    panel.append(element('h3', 'Active profile settings'));
    const form = element('div', null, 'profile-form');

    const nameRow = element('div', null, 'profile-row');
    nameRow.append(element('label', 'Profile name'));
    const nameInput = element('input');
    nameInput.type = 'text';
    nameInput.maxLength = 60;
    nameInput.value = prof.name;
    nameRow.append(nameInput);

    let chosenAccent = prof.accent || '#14b8c4';
    const accentRow = element('div', null, 'profile-row');
    accentRow.append(element('label', 'Avatar accent'));
    const swatches = element('div', null, 'profile-swatches');
    for (const [labelName, hex] of PROFILE_COLORS) {
      const sw = button('', () => {
        chosenAccent = hex;
        for (const el of swatches.children) el.classList.toggle('active', el === sw);
      }, labelName + ' accent');
      sw.type = 'button';
      sw.className = 'profile-swatch' + (chosenAccent.toLowerCase() === hex ? ' active' : '');
      sw.style.background = hex;
      swatches.append(sw);
    }
    accentRow.append(swatches);

    const artRow = element('div', null, 'profile-row');
    artRow.append(element('label', 'Welcome artwork'));
    const artSelect = element('select');
    for (const [val, text] of Object.entries(THEME_LABELS)) {
      const opt = element('option', text);
      opt.value = val;
      if ((prof.theme || 'eclipse') === val) opt.selected = true;
      artSelect.append(opt);
    }
    artSelect.onchange = () => theme(artSelect.value);
    artRow.append(artSelect);

    const policyRow = element('div', null, 'profile-row');
    policyRow.append(element('label', 'Tool policy'));
    const policySelect = element('select');
    for (const [val, text] of [['allow-explicit', 'YOLO (allow cataloged tools)'], ['ask', 'Ask (confirm before running)'], ['deny', 'Deny (tools disabled)']]) {
      const opt = element('option', text);
      opt.value = val;
      if (normalizePolicy(prof.approval_policy) === val) opt.selected = true;
      policySelect.append(opt);
    }
    policyRow.append(policySelect);

    const modelRow = element('div', null, 'profile-row');
    modelRow.append(element('label', 'Preferred model'));
    const modelInput = element('input');
    modelInput.type = 'text';
    modelInput.placeholder = 'provider/model (optional, e.g. openai/gpt-5.4)';
    modelInput.value = prof.default_model || '';
    modelRow.append(modelInput);

    const formMsg = element('small', '');
    const actions = element('div', null, 'line');
    const saveBtn = button('Save profile', async () => {
      saveBtn.disabled = true;
      formMsg.textContent = '';
      try {
        await mutateProfiles(
          {
            op: 'update',
            id: prof.id,
            name: nameInput.value.trim(),
            accent: chosenAccent,
            theme: artSelect.value,
            approval_policy: policySelect.value,
            default_model: modelInput.value.trim()
          },
          {applyDraftDefaults: true, applyOpenSession: true}
        );
        openProfilesAndSettings();
      } catch (err) {
        formMsg.textContent = err.message;
        saveBtn.disabled = false;
      }
    });
    actions.append(saveBtn);

    if (data.items.length > 1 && prof.id !== 'default') {
      const delBtn = button('Delete profile', async () => {
        delBtn.disabled = true;
        try {
          await mutateProfiles({op: 'delete', id: prof.id}, {applyDraftDefaults: true, applyOpenSession: true});
          openProfilesAndSettings();
        } catch (err) {
          formMsg.textContent = err.message;
          delBtn.disabled = false;
        }
      });
      actions.append(delBtn);
    }

    form.append(nameRow, accentRow, artRow, policyRow, modelRow, actions, formMsg);
    panel.append(form);
  }

  panel.append(element('h3', 'Projects'), element('p', workspace.root));
  if (!direct(view.p) || view.p.id !== '.') panel.append(button('＋ New project', openCreateProject));
  const recents = [...workspace.projects].sort((a, b) => (prefs(b).visited || 0) - (prefs(a).visited || 0));
  for (const p of recents) {
    const pPref = prefs(p);
    const card = element('div', null, 'line');
    const titleBtn = button((pPref.icon || '◇') + ' ' + label(p) + (pPref.hidden ? ' · hidden' : ''), () => customize(p));
    card.append(titleBtn);
    if (pPref.hidden) card.append(button('Show', () => { persistPref(p, null, {hidden: false}); dialog.close(); rail(); }));
    panel.append(card);
  }
  panel.append(element('h3', 'Keyboard'), element('p', 'Enter / Ctrl+Enter to send · Shift+Enter for a new line · Ctrl/⌘+K to search · Esc to close panes'));
}

$('profiles').onclick = $('settings').onclick = $('open-settings').onclick = openProfilesAndSettings;

function insert(text) {
  if (bytes(input.value + text) > 8192) throw new Error('Message exceeds 8,192 bytes. Shorten the text first.');
  input.setRangeText(text, input.selectionStart, input.selectionEnd, 'end');
  input.dispatchEvent(new Event('input'));
  if (dialog.open) dialog.close();
  input.focus();
}

async function attachTextFile(file) {
  const origin = view;
  if (!file || !origin || input.disabled) return;
  try {
    if (file.size > 8192) throw new Error('Choose a text file under 8 KiB (8,192 bytes).');
    const text = new TextDecoder('utf-8', {fatal: true}).decode(await file.arrayBuffer());
    if (text.includes('\0')) throw new Error('Binary files are not supported. Choose a plain UTF-8 text file.');
    if (origin === view) insert('\nFile ' + file.name + '\n' + text + '\n');
  } catch (err) {
    if (origin === view) notice(err.message, () => $('file').click());
  }
}

$('attach').onclick = () => { toggleMoreMenu(false); $('file').click(); };
$('file').onchange = async () => {
  const file = $('file').files[0];
  $('file').value = '';
  await attachTextFile(file);
};

$('composer').addEventListener('dragenter', e => {
  if (e.dataTransfer?.types?.includes('Files')) {
    e.preventDefault();
    $('composer').classList.add('drag-over');
  }
});
$('composer').addEventListener('dragover', e => {
  if (e.dataTransfer?.types?.includes('Files')) {
    e.preventDefault();
    $('composer').classList.add('drag-over');
  }
});
$('composer').addEventListener('dragleave', e => {
  if (!$('composer').contains(e.relatedTarget)) $('composer').classList.remove('drag-over');
});
$('composer').addEventListener('drop', async e => {
  $('composer').classList.remove('drag-over');
  const file = e.dataTransfer?.files?.[0];
  if (!file) return;
  e.preventDefault();
  await attachTextFile(file);
});

async function openProjectFile(p, filename) {
  try {
    const data = await api('file', {project: p.id, name: filename});
    if (!dialog.open || !$('context').hasAttribute('aria-current') || !dialog.classList.contains('settings-page')) return;
    openSettings('context', data.name + ' · Source file');
    panel.append(button('← Project context', context));
    if (data.truncated) panel.append(element('p', 'Preview limited to the first 16,384 bytes.'));
    panel.append(
      copy(data.text),
      button('Insert in draft', () => insert('\nFile ' + data.name + '\n' + data.text.slice(0, 4000) + '\n')),
      codeBlock(data.text, data.name.endsWith('.md') ? 'markdown' : 'text')
    );
  } catch (err) {
    notice(err.message, () => context());
  }
}

async function context() {
  const {p, s} = view;
  openSettings('context', 'Project context & sources');
  const active = resolvedActiveModel(view);
  const summary = element('div');
  summary.append(
    element('h3', label(p)),
    element('code', p.root),
    element('p', 'Wisp runs locally with your account permissions. Tools and plugins may read or change files outside this folder. Prompts and inserted text can reach the configured provider.'),
    element('h3', 'Runtime & trust'),
    element('p', active.label + ' · Tool policy: ' + policyMeta(sessionPolicy(view)).fullLabel + ' · Trust: ' + (p.trust || 'undecided'))
  );
  if (prefs(p).note) summary.append(element('p', 'Note: ' + prefs(p).note));
  panel.append(summary);

  const dynamic = element('div');
  dynamic.append(element('p', 'Loading project sources…'));
  panel.append(dynamic);
  try {
    const data = await api('sources', {project: p.id});
    dynamic.replaceChildren();
    dynamic.append(element('h3', 'Instruction files'));
    if (!data.instructions.length) dynamic.append(element('p', data.trust === 'never' ? 'Foreign instructions skipped (trust: never).' : 'None listed'));
    for (const instr of data.instructions) {
      const box = element('details');
      box.append(
        element('summary', instr.name + (instr.truncated ? ' (truncated)' : '')),
        element('div', 'Source: ' + instr.provenance, 'meta'),
        element('pre', instr.text),
        button('Insert in draft', () => insert('\n' + instr.name + '\n' + instr.text.slice(0, 2000) + '\n'))
      );
      dynamic.append(box);
    }

    dynamic.append(element('h3', 'Saved summaries & excerpts'));
    if (!data.saved.length) dynamic.append(element('p', 'Use "Save excerpt" on any reply to build reusable project context.'));
    for (const item of data.saved) {
      const box = element('details');
      box.append(
        element('summary', item.source),
        element('div', 'Provenance: ' + item.source + (item.session ? ' · session ' + item.session : ''), 'meta'),
        element('pre', item.text),
        button('Insert in draft', () => insert('\n' + item.source + '\n' + item.text + '\n')),
        !direct(p) ? button('New chat from source', () => {
          if (sending) return;
          select(p, 'new');
          try { insert('Context from ' + item.source + '\n' + item.text.slice(0, 1800) + '\n\n'); }
          catch (err) { notice(err.message, () => input.focus()); }
        }) : '',
        button('Remove', async () => {
          await api('sources', {project: p.id}, JSON.stringify({op: 'remove', id: item.id}));
          context();
        })
      );
      dynamic.append(box);
    }

    dynamic.append(element('h3', 'Project memory'));
    if (data.trust === 'never') {
      dynamic.append(element('p', 'Memory disabled while project trust is set to never.'));
    } else {
      const memForm = element('form', null, 'line');
      const memInput = element('input');
      memInput.type = 'text'; memInput.maxLength = 500;
      memInput.placeholder = 'Remember a durable project fact…';
      const memSave = element('button', 'Remember');
      memSave.type = 'submit';
      memForm.append(memInput, memSave);
      memForm.onsubmit = async e => {
        e.preventDefault();
        if (!memInput.value.trim()) return;
        memSave.disabled = true;
        try {
          await api('sources', {project: p.id}, JSON.stringify({op: 'remember', text: memInput.value.trim()}));
          context();
        } catch (err) {
          notice(err.message);
          memSave.disabled = false;
        }
      };
      dynamic.append(memForm);
      if (!data.memory.length) dynamic.append(element('p', 'No saved project memory facts yet.'));
      for (const fact of data.memory) {
        const card = element('div', null, 'card');
        card.append(
          element('div', 'Fact #' + fact.seq, 'meta'),
          element('p', fact.text),
          button('Insert in draft', () => insert('\nMemory #' + fact.seq + ': ' + fact.text + '\n'))
        );
        dynamic.append(card);
      }
    }

    const files = Array.isArray(data.files) ? data.files : p.files;
    p.files = files;
    dynamic.append(element('h3', 'Source files · up to 60'));
    if (!files.length) dynamic.append(element('p', 'No top-level files discovered.'));
    for (const file of files) {
      dynamic.append(button(file, () => openProjectFile(p, file), 'Open ' + file));
    }
  } catch (err) {
    dynamic.replaceChildren(element('p', err.message));
  }
  dynamic.append(button('Refresh workspace', () => load(history.state)));
}
$('context').onclick = () => { toggleMoreMenu(false); context(); };

function authPostureLabel(authSource) {
  switch (authSource) {
    case 'api_key': return {text: 'API key', cls: 'pill ok'};
    case 'oauth': return {text: 'OAuth', cls: 'pill ok'};
    case 'keyless': return {text: 'Keyless', cls: 'pill ok'};
    case 'external': return {text: 'External auth', cls: 'pill ok'};
    case 'expired': return {text: 'Expired token', cls: 'pill off'};
    case 'error': return {text: 'Config error', cls: 'pill off'};
    default: return {text: 'Needs login', cls: 'pill warn'};
  }
}

async function openModelPicker(initialOptions) {
  const originView = view;
  const pickerOpts = (initialOptions && typeof initialOptions === 'object' && !('target' in initialOptions))
    ? initialOptions
    : {};
  const pickerTitle = 'Models · ChatGPT, Gemini, Claude & Providers';
  openPanel(pickerTitle, 'palette');

  const topBar = element('div', null, 'picker-top');
  const searchRow = element('div', null, 'picker-search-row');
  const filterInput = element('input', null, 'model-filter');
  filterInput.type = 'search';
  filterInput.placeholder = 'Search ChatGPT, Gemini, Claude, SubQ or Pi models…';
  filterInput.setAttribute('aria-label', 'Filter providers or models');
  const activePill = element('span', null, 'picker-active-pill');
  searchRow.append(filterInput, activePill);

  const pickerNotice = element('div', null, 'truth-banner');
  pickerNotice.hidden = true;
  topBar.append(searchRow, pickerNotice);

  const shell = element('div', null, 'picker-shell');
  const railPane = element('div', null, 'picker-rail');
  const mainPane = element('div', null, 'picker-main');
  shell.append(railPane, mainPane);

  const footer = element('div', null, 'picker-footer');
  const saveDefaultRow = element('label', null, 'check-row');
  const saveDefaultCheck = element('input');
  saveDefaultCheck.type = 'checkbox';
  saveDefaultRow.append(saveDefaultCheck, element('span', 'Also save as project default'));
  const expandedProviders = new Set();
  let selectedProvider = typeof pickerOpts.provider === 'string' && pickerOpts.provider ? pickerOpts.provider : 'all';
  let editingAuthProvider = pickerOpts.editAuth && selectedProvider !== 'all' ? selectedProvider : null;

  function showPickerNotice(msg, isWarn = true) {
    pickerNotice.hidden = !msg;
    pickerNotice.textContent = msg;
    pickerNotice.classList.toggle('warn', isWarn);
  }

  async function selectModel(pInfo, modelId) {
    if (workspace.demo) {
      showPickerNotice('Demo mode (--demo) runs local echo only. Restart wisp web without --demo to use ' + pInfo.display_name + ' (' + modelId + ').');
      return;
    }
    if (!pInfo.configured) {
      showPickerNotice(pInfo.display_name + ' is not configured (' + pInfo.auth_source + '). Run `' + pInfo.setup_hint + '` first.');
      return;
    }
    if (isRunning(originView)) {
      showPickerNotice('Wait for the active run to finish before switching models.');
      return;
    }
    if (originView.s.key !== 'new' && originView.s.id !== 'chat') {
      showPickerNotice('Read-only journal cannot switch models.');
      return;
    }
    try {
      if (originView.s.key === 'new') {
        if (saveDefaultCheck.checked) {
          await api('model', {project: originView.p.id, key: 'new', session: 'new'},
            JSON.stringify({provider: pInfo.id, model: modelId, save_project_default: true}));
          originView.p.prefs = originView.p.prefs || {};
          originView.p.prefs.default_model = pInfo.id + '/' + modelId;
        }
        setPendingModel(originView.p, {provider: pInfo.id, model: modelId});
      } else {
        await api('model', {project: originView.p.id, key: originView.s.key, session: originView.s.id},
          JSON.stringify({provider: pInfo.id, model: modelId, save_project_default: saveDefaultCheck.checked}));
        originView.s.provider = pInfo.id;
        originView.s.model = modelId;
        if (saveDefaultCheck.checked) {
          originView.p.prefs = originView.p.prefs || {};
          originView.p.prefs.default_model = pInfo.id + '/' + modelId;
        }
      }
      await refreshModels(originView);
      rail();
      dialog.close();
    } catch (err) {
      showPickerNotice(err.message);
    }
  }

  function renderPickerBody() {
    const active = resolvedActiveModel(originView);
    activePill.textContent = 'Active: ' + active.label;
    activePill.className = 'picker-active-pill' + (workspace.demo || !active.configured ? ' warn' : '');

    if (workspace.demo && pickerNotice.hidden) {
      showPickerNotice('Demo mode (--demo) runs local echo only. Restart wisp web without --demo to switch live models.', true);
    }

    footer.replaceChildren();
    if (!workspace.demo) {
      footer.append(saveDefaultRow);
      const clearBtn = button('Use configured default', async () => {
        if (isRunning(originView)) {
          showPickerNotice('Wait for the active run to finish before switching models.');
          return;
        }
        try {
          if (originView.s.key === 'new') {
            setPendingModel(originView.p, null);
            if (saveDefaultCheck.checked) {
              await api('model', {project: originView.p.id, key: 'new', session: 'new'}, JSON.stringify({clear: true, save_project_default: true}));
              originView.p.prefs.default_model = null;
            }
          } else {
            await api('model', {project: originView.p.id, key: originView.s.key, session: originView.s.id}, JSON.stringify({clear: true, save_project_default: saveDefaultCheck.checked}));
            originView.s.provider = '';
            originView.s.model = '';
            if (saveDefaultCheck.checked) originView.p.prefs.default_model = null;
          }
          await refreshModels(originView);
          rail();
          showPickerNotice('Reverted to configured default.', false);
        } catch (err) {
          showPickerNotice(err.message);
        }
      });
      footer.append(clearBtn);
    }
    footer.hidden = !footer.childElementCount;

    railPane.replaceChildren();
    mainPane.replaceChildren();
    if (!modelsData) {
      const fallback = element('div', null, 'provider-group');
      fallback.append(
        element('b', 'Loading configured providers & models…'),
        element('p', 'Fetching ChatGPT, Gemini, Claude, SubQ & Pi catalogs from /api/v0/models.')
      );
      mainPane.append(fallback);
      return;
    }

    const filterQuery = filterInput.value.trim().toLowerCase();
    const providers = modelsData.providers || [];
    const matchesFor = pInfo => {
      if (!filterQuery) return pInfo.models || [];
      const providerMatches = (pInfo.display_name || '').toLowerCase().includes(filterQuery) ||
        (pInfo.id || '').toLowerCase().includes(filterQuery);
      const modelHits = (pInfo.models || []).filter(m =>
        (m.id || '').toLowerCase().includes(filterQuery) ||
        (m.label || '').toLowerCase().includes(filterQuery)
      );
      return providerMatches && modelHits.length === 0 ? (pInfo.models || []) : modelHits;
    };

    const allBtn = button('', () => {
      selectedProvider = 'all';
      editingAuthProvider = null;
      renderPickerBody();
    });
    allBtn.className = 'picker-rail-btn' + (selectedProvider === 'all' ? ' selected' : '');
    const allLeft = element('span', null, 'picker-rail-left');
    allLeft.append(element('span', null, 'state-dot done'), element('span', 'All providers', 'provider-title'));
    const totalCount = providers.reduce((sum, p) => sum + (p.models?.length || 0), 0);
    allBtn.append(allLeft, element('span', String(totalCount), 'picker-rail-count'));
    railPane.append(allBtn);

    const readyProviders = providers.filter(p => p.configured);
    const setupProviders = providers.filter(p => !p.configured);
    const appendRailSection = (titleText, list) => {
      if (!list.length) return;
      railPane.append(element('div', titleText, 'picker-rail-label'));
      for (const pInfo of list) {
        const isSel = selectedProvider === pInfo.id;
        const isActProv = !workspace.demo && active.provider === pInfo.id;
        const btn = button('', () => {
          selectedProvider = pInfo.id;
          if (editingAuthProvider && editingAuthProvider !== pInfo.id) editingAuthProvider = null;
          renderPickerBody();
        });
        btn.className = 'picker-rail-btn' + (isSel ? ' selected' : '');
        const left = element('span', null, 'picker-rail-left');
        const dotCls = isActProv ? 'state-dot running' : (pInfo.configured ? 'state-dot done' : 'state-dot');
        left.append(element('span', null, dotCls), element('span', pInfo.display_name, 'provider-title'));
        btn.append(left, element('span', String(pInfo.models?.length || 0), 'picker-rail-count'));
        railPane.append(btn);
      }
    };
    appendRailSection('Ready', readyProviders);
    appendRailSection('Setup required', setupProviders);

    const shownProviders = selectedProvider === 'all'
      ? providers
      : providers.filter(p => p.id === selectedProvider);

    let renderedGroups = 0;
    for (const pInfo of shownProviders) {
      const matchingModels = matchesFor(pInfo);
      const providerMatches = (pInfo.display_name || '').toLowerCase().includes(filterQuery) ||
        (pInfo.id || '').toLowerCase().includes(filterQuery);
      if (filterQuery && matchingModels.length === 0 && !providerMatches) {
        continue;
      }
      renderedGroups++;
      const group = element('section', null, 'provider-group');
      const head = element('div', null, 'picker-group-head');
      const leftHead = element('div', null, 'provider-head-left');
      leftHead.append(element('span', pInfo.display_name, 'provider-group-name'));
      const rightHead = element('div', null, 'provider-head-right');
      const badge = authPostureLabel(pInfo.auth_source);
      rightHead.append(element('span', badge.text, badge.cls));
      if (!pInfo.configured || pInfo.file_stored) {
        const isEditing = editingAuthProvider === pInfo.id;
        const authBtnLabel = isEditing ? 'Close' : (pInfo.configured ? 'Manage key' : 'Connect');
        const authBtn = button(authBtnLabel, () => {
          editingAuthProvider = isEditing ? null : pInfo.id;
          selectedProvider = pInfo.id;
          renderPickerBody();
        });
        authBtn.className = 'picker-connect-btn' + (pInfo.configured ? ' subtle' : '');
        rightHead.append(authBtn);
      }
      head.append(leftHead, rightHead);
      group.append(head);

      if (editingAuthProvider === pInfo.id) {
        const authBox = element('div', null, 'picker-auth-box');
        const noteText = pInfo.file_stored && pInfo.external_available
          ? 'API key stored in credentials.env (0600). Disconnecting it lets Pi / external auth handle ' + pInfo.display_name + '.'
          : 'Stored locally with 0600 permissions in credentials.env. Keys stay on your machine and are never echoed back.';
        authBox.append(element('div', noteText, 'picker-group-sub'));

        const keyRow = element('div', null, 'picker-auth-row');
        const keyInput = element('input');
        keyInput.type = 'password';
        keyInput.autocomplete = 'off';
        keyInput.placeholder = pInfo.keyless_supported
          ? 'Optional API key for ' + pInfo.display_name
          : 'Paste ' + pInfo.display_name + ' API key…';
        keyInput.setAttribute('aria-label', pInfo.display_name + ' API key');

        const urlInput = element('input');
        urlInput.type = 'url';
        urlInput.autocomplete = 'off';
        urlInput.placeholder = pInfo.default_base_url
          ? 'Endpoint URL override (' + pInfo.default_base_url + ')'
          : 'Endpoint URL (https://... or http://...)';
        urlInput.setAttribute('aria-label', pInfo.display_name + ' endpoint URL');

        const submitKey = async () => {
          const apiKey = keyInput.value.trim();
          const baseUrl = urlInput.value.trim();
          if (!apiKey) {
            showPickerNotice('Paste an API key for ' + pInfo.display_name + ' first.');
            return;
          }
          try {
            const res = await api('provider', {}, JSON.stringify({
              op: 'connect',
              provider: pInfo.id,
              api_key: apiKey,
              base_url: baseUrl
            }));
            keyInput.value = '';
            editingAuthProvider = null;
            await refreshModels(originView);
            rail();
            renderPickerBody();
            showPickerNotice(res.status_note || (pInfo.display_name + ' connected.'), false);
          } catch (err) {
            showPickerNotice(err.message);
          }
        };
        keyInput.onkeydown = e => {
          if (e.key === 'Enter') { e.preventDefault(); submitKey(); }
        };
        const saveKeyBtn = button('Save key', submitKey);
        saveKeyBtn.className = 'picker-auth-primary';
        keyRow.append(keyInput, urlInput, saveKeyBtn);
        authBox.append(keyRow);

        const extraRow = element('div', null, 'picker-auth-row');
        if (pInfo.keyless_supported) {
          const keylessBtn = button('Use keyless local endpoint', async () => {
            try {
              const res = await api('provider', {}, JSON.stringify({
                op: 'connect',
                provider: pInfo.id,
                keyless: true,
                base_url: urlInput.value.trim()
              }));
              editingAuthProvider = null;
              await refreshModels(originView);
              rail();
              renderPickerBody();
              showPickerNotice(res.status_note || (pInfo.display_name + ' local endpoint saved.'), false);
            } catch (err) {
              showPickerNotice(err.message);
            }
          });
          extraRow.append(keylessBtn);
        }
        if (pInfo.file_stored) {
          const removeLabel = pInfo.external_available
            ? 'Disconnect credentials.env (use Pi auth)'
            : 'Disconnect stored key';
          const disconnectBtn = button(removeLabel, async () => {
            try {
              const res = await api('provider', {}, JSON.stringify({
                op: 'disconnect',
                provider: pInfo.id
              }));
              editingAuthProvider = null;
              await refreshModels(originView);
              rail();
              renderPickerBody();
              showPickerNotice(
                res.configured
                  ? (pInfo.display_name + ' now uses ' + (res.status_note || res.auth_source) + '.')
                  : (pInfo.display_name + ' disconnected.'),
                false
              );
            } catch (err) {
              showPickerNotice(err.message);
            }
          });
          disconnectBtn.className = 'picker-auth-danger';
          extraRow.append(disconnectBtn);
        }
        if (extraRow.childElementCount) authBox.append(extraRow);
        group.append(authBox);
      }

      if (!pInfo.configured && pInfo.setup_hint) {
        group.append(element('div', 'CLI option: ' + pInfo.setup_hint, 'picker-group-sub'));
      } else if (pInfo.auth_source === 'error' && pInfo.status_note) {
        group.append(element('div', pInfo.status_note, 'picker-group-sub'));
      }

      if (selectedProvider === pInfo.id && pInfo.configured && !workspace.demo) {
        const customRow = element('div', null, 'picker-custom-row');
        const customInput = element('input');
        customInput.type = 'text';
        customInput.placeholder = 'Enter any ' + pInfo.display_name + ' model id…';
        customInput.setAttribute('aria-label', 'Custom model id');
        const useBtn = button('Use model', () => {
          const val = customInput.value.trim();
          if (!val) {
            showPickerNotice('Enter a valid model id first.');
            return;
          }
          selectModel(pInfo, val);
        });
        customInput.onkeydown = e => {
          if (e.key === 'Enter') {
            e.preventDefault();
            useBtn.click();
          }
        };
        customRow.append(customInput, useBtn);
        group.append(customRow);
      }

      if (matchingModels.length) {
        const showAll = selectedProvider !== 'all' || Boolean(filterQuery) || expandedProviders.has(pInfo.id);
        let visibleModels = showAll ? matchingModels : matchingModels.slice(0, 6);
        if (!showAll && active.provider === pInfo.id && active.model &&
            !visibleModels.some(m => m.id === active.model)) {
          const activeEntry = matchingModels.find(m => m.id === active.model);
          if (activeEntry) visibleModels = [activeEntry, ...visibleModels.slice(0, 5)];
        }
        const list = element('div', null, 'model-list');
        for (const m of visibleModels) {
          const isCurrent = !workspace.demo && active.provider === pInfo.id && active.model === m.id;
          const chip = document.createElement('button');
          chip.type = 'button';
          chip.className = 'model-chip' + (isCurrent ? ' active' : '');
          const mainLeft = element('div', null, 'model-row-main');
          mainLeft.append(element('span', m.label || m.id, 'model-chip-name'));
          if (m.label && m.label !== m.id) {
            mainLeft.append(element('span', m.id, 'model-chip-id'));
          }
          const capRow = element('div', null, 'cap-row');
          if (m.image_input) capRow.append(element('span', 'Vision', 'cap-pill teal'));
          if (m.thinking) capRow.append(element('span', 'Reasoning', 'cap-pill teal'));
          if (m.context_tokens) capRow.append(element('span', Math.round(m.context_tokens / 1000) + 'k', 'cap-pill'));
          if (isCurrent) capRow.append(element('span', 'Active', 'cap-pill teal'));
          chip.append(mainLeft, capRow);
          chip.onclick = () => selectModel(pInfo, m.id);
          list.append(chip);
        }
        group.append(list);
        if (selectedProvider === 'all' && !filterQuery && matchingModels.length > 6) {
          const toggleText = expandedProviders.has(pInfo.id)
            ? 'Show fewer'
            : 'Show all ' + matchingModels.length + ' models';
          const moreBtn = button(toggleText, () => {
            if (expandedProviders.has(pInfo.id)) expandedProviders.delete(pInfo.id);
            else expandedProviders.add(pInfo.id);
            renderPickerBody();
          });
          moreBtn.className = 'show-more-btn';
          group.append(moreBtn);
        }
      } else {
        group.append(element('div', pInfo.configured
          ? 'No cached models yet — enter a model id above or run `' + (pInfo.setup_hint || ('wisp models ' + pInfo.id)) + '`.'
          : 'Sign in first to enable models.', 'picker-group-sub'));
      }
      mainPane.append(group);
    }

    if (renderedGroups === 0) {
      mainPane.append(element('p', 'No models matched "' + filterInput.value.trim() + '". Clear the filter or select a provider on the left to enter a custom model id.', 'picker-group-sub'));
    }
  }

  filterInput.oninput = () => renderPickerBody();
  panel.append(topBar, shell, footer);
  renderPickerBody();
  filterInput.focus();
  await refreshModels(originView);
  if (dialog.open && $('panel-title').textContent === pickerTitle) {
    renderPickerBody();
  }
}
$('model').onclick = openModelPicker;

// Treat every journal string as text. Markdown is deliberately limited to
// structural elements. No HTML, link navigation, or remote image requests.
function copy(text) {
  const action = button('Copy', async () => {
    try { await navigator.clipboard.writeText(text); action.textContent = 'Copied'; }
    catch { action.textContent = 'Copy blocked'; }
    setTimeout(() => action.textContent = 'Copy', 1800);
  });
  return action;
}

function codeBlock(text, lang) {
  const pre = element('pre');
  if (lang === 'diff') {
    for (const line of text.split('\n')) {
      pre.append(element('span', line + '\n', line.startsWith('+') ? 'plus' : line.startsWith('-') ? 'minus' : ''));
    }
  } else {
    pre.textContent = text;
  }
  return pre;
}

function closeCanvas() {
  $('canvas').hidden = true;
  canvasState = null;
}
$('canvas-close').onclick = closeCanvas;

function renderCanvasBody() {
  if (!canvasState) return;
  const body = $('canvas-body');
  body.replaceChildren();
  const {text, lang, rawLength, mode} = canvasState;
  if (rawLength > text.length) {
    body.append(element('div', 'Preview and actions limited to the first 65,536 characters.', 'truth-banner'));
  }
  if (mode === 'raw') {
    body.append(codeBlock(text, 'text'));
    return;
  }
  let shown = text;
  if (lang === 'json') {
    try { shown = JSON.stringify(JSON.parse(text), null, 2); } catch {}
  }
  if (['md', 'markdown'].includes(lang)) {
    markdown(body, shown, false);
  } else {
    body.append(codeBlock(shown, lang));
  }
}

function openCanvas(source, type = 'text', title = '') {
  const lang = /^[\w+-]{1,25}$/.test(type) ? type : 'text';
  const text = source.slice(0, 65536);
  const toggleable = ['md', 'markdown', 'json', 'diff'].includes(lang);
  canvasState = {text, lang, rawLength: source.length, mode: 'formatted'};
  $('canvas-title').textContent = title || (lang + ' · Preview');
  $('canvas-type').textContent = lang;
  $('canvas-mode').hidden = !toggleable;
  $('canvas-mode').textContent = 'Raw';
  $('canvas-mode').onclick = () => {
    if (!canvasState) return;
    canvasState.mode = canvasState.mode === 'formatted' ? 'raw' : 'formatted';
    $('canvas-mode').textContent = canvasState.mode === 'formatted' ? 'Raw' : 'Formatted';
    renderCanvasBody();
  };
  $('canvas-copy').onclick = async () => {
    const btn = $('canvas-copy');
    try { await navigator.clipboard.writeText(text); btn.textContent = 'Copied'; }
    catch { btn.textContent = 'Copy blocked'; }
    setTimeout(() => btn.textContent = 'Copy', 1800);
  };
  $('canvas-download').onclick = () => {
    const url = URL.createObjectURL(new Blob([text], {type: 'text/plain'}));
    const link = element('a');
    link.href = url; link.download = 'wisp-' + lang + '.txt'; link.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  };
  $('canvas').hidden = false;
  renderCanvasBody();
}

function artifact(source, type = 'text', title = '') {
  if (dialog.open && dialog.classList.contains('settings-page')) dialog.close();
  openCanvas(source, type, title);
}

function appendInlineMarkdown(node, text) {
  for (const piece of text.split(/(`[^`]+`|\*\*[^*]+\*\*|\*[^*\n]+\*)/g)) {
    if (piece.length > 2 && piece.startsWith('`') && piece.endsWith('`')) {
      node.append(element('code', piece.slice(1, -1)));
    } else if (piece.length > 4 && piece.startsWith('**') && piece.endsWith('**')) {
      node.append(element('strong', piece.slice(2, -2)));
    } else if (piece.length > 2 && piece.startsWith('*') && piece.endsWith('*') && !piece.startsWith('**')) {
      node.append(element('em', piece.slice(1, -1)));
    } else {
      node.append(piece);
    }
  }
}

function markdown(parent, text, actions = true) {
  if (/^(diff --git |@@ |--- .*\n\+\+\+ )/.test(text)) {
    if (actions) parent.append(button('Review diff', () => artifact(text, 'diff', 'Diff preview')));
    parent.append(codeBlock(text, 'diff'));
    return;
  }
  const sections = text.split(/^```([^\n`]*)\n([\s\S]*?)^```[ \t]*$/gm);
  for (let i = 0; i < sections.length; i += 3) {
    const lines = sections[i].trim().split('\n');
    let listNode = null;
    let listTag = '';
    const flushList = () => {
      if (listNode) { parent.append(listNode); listNode = null; listTag = ''; }
    };
    for (const line of lines) {
      const trimmed = line.trim();
      if (!trimmed) { flushList(); continue; }
      if (/^([-*_]){3,}$/.test(trimmed)) {
        flushList();
        parent.append(element('hr', null, 'md-hr'));
        continue;
      }
      const hMatch = line.match(/^(#{1,6}) (.*)$/);
      if (hMatch) {
        flushList();
        const tag = hMatch[1].length <= 2 ? 'h3' : 'h4';
        const h = element(tag);
        appendInlineMarkdown(h, hMatch[2]);
        parent.append(h);
        continue;
      }
      if (line.startsWith('> ')) {
        flushList();
        const q = element('blockquote', null, 'md-quote');
        appendInlineMarkdown(q, line.slice(2));
        parent.append(q);
        continue;
      }
      const ulMatch = line.match(/^\s*[-*] (.*)$/);
      if (ulMatch) {
        if (listTag !== 'ul') { flushList(); listTag = 'ul'; listNode = element('ul', null, 'md-list'); }
        const li = element('li');
        appendInlineMarkdown(li, ulMatch[1]);
        listNode.append(li);
        continue;
      }
      const olMatch = line.match(/^\s*\d+\. (.*)$/);
      if (olMatch) {
        if (listTag !== 'ol') { flushList(); listTag = 'ol'; listNode = element('ol', null, 'md-list'); }
        const li = element('li');
        appendInlineMarkdown(li, olMatch[1]);
        listNode.append(li);
        continue;
      }
      flushList();
      const p = element('p');
      appendInlineMarkdown(p, line);
      parent.append(p);
    }
    flushList();

    const code = sections[i + 2], lang = sections[i + 1]?.trim() || 'text';
    if (code == null) continue;
    const figure = element('figure'), caption = element('figcaption', null, 'line');
    caption.append(element('span', lang, 'pill'));
    const figActions = element('span', null, 'fig-actions');
    figActions.append(copy(code));
    if (actions) figActions.append(button('Preview', () => artifact(code, lang, lang + ' · Code')));
    caption.append(figActions);
    figure.append(caption, codeBlock(code, lang));
    parent.append(figure);
  }
}

function decode(event) {
  const raw = new TextDecoder().decode(Uint8Array.from(atob(event.payload), c => c.charCodeAt(0)));
  const split = event.kind === 'custom' ? raw.indexOf('\n') : -1;
  const tag = split < 0 ? '' : raw.slice(0, split);
  const text = raw.slice(split + 1);
  let fact;
  if (tag === 'eve/run-fact-v0' || tag === 'eve/session-phase-v0' || tag === 'eve/provider-failure-v0') {
    try { const data = JSON.parse(text); if (data?.v === 1) fact = data; } catch {}
  }
  return {event, raw, tag, text, fact};
}

function describe({event, tag, fact}) {
  if (tag === 'eve/provider-failure-v0' && fact) {
    return 'Provider error · ' + (fact.provider || 'provider') + ' · ' + (fact.detail || fact.class || 'failed');
  }
  if (fact?.kind === 'approval') return 'Approval · ' + fact.tool + ' · ' + fact.decision;
  if (fact?.kind === 'call') return [fact.tool, fact.status, fact.took_ms + ' ms'].join(' · ');
  if (fact?.phase) return fact.phase;
  if (event.kind === 'recovered-tail') return 'Recovered journal tail';
  if (event.call) return event.call + ' · ' + (event.kind === 'message' ? 'Output' : event.kind);
  return tag || event.kind;
}

function activityStatus(item) {
  const fact = item.fact;
  if (fact?.kind === 'call') {
    return ['ok','done'].includes(fact.status) ? 'done' : fact.status === 'failed' ? 'failed' : 'running';
  }
  if (fact?.kind === 'approval') {
    return /^Allowed|^approved$/.test(fact.decision) ? 'done' : /^Denied|^denied$/.test(fact.decision) ? 'failed' : 'waiting';
  }
  return '';
}

function activity(item, raw = false) {
  const {event, fact, text} = item;
  const details = element('details');
  const dotCls = activityStatus(item);
  if (dotCls) details.dataset.status = dotCls;
  const summary = element('summary');
  if (dotCls) summary.append(element('span', null, 'state-dot ' + dotCls));
  summary.append(element('span', '#' + event.sequence + ' · ' + describe(item)));
  details.append(summary);
  const body = raw ? item.raw : fact?.kind === 'approval' ? [fact.scope, fact.detail].join('\n') :
    fact?.kind === 'call' ? [fact.subject, fact.arguments, fact.reason].filter(Boolean).join('\n') : text;
  const actionRow = element('div', null, 'card-actions');
  actionRow.append(copy(body), button('Preview', () => artifact(body, /^(diff --git |@@ |--- )/.test(body) ? 'diff' : 'text', describe(item))));
  details.append(element('pre', body), actionRow);
  if (raw) details.append(element('pre', JSON.stringify(event, null, 2)));
  return details;
}

async function applySessionPolicy(v, nextPolicy) {
  if (!v || !['new', 'chat'].includes(v.s.id)) return;
  const canonical = normalizePolicy(nextPolicy);
  if (approvalBusy) return;
  approvalBusy = true;
  try {
    const change = await api('policy', {project: v.p.id, key: v.s.key, session: v.s.id}, JSON.stringify({policy: canonical}));
    if (v.s.key === 'new') {
      setPendingPolicy(v.p, canonical);
    } else {
      v.s.approval = change.active_policy;
      v.run.next_policy = change.next_policy;
    }
    const meta = policyMeta(canonical);
    v.flash = change.next_policy ? '' : meta.fullLabel + ' active';
    if (v !== view) return;
    if (canonical === 'allow-explicit' && v.run?.pending_approval) {
      v.run.pending_approval = null;
      renderApprovalDock(v);
    }
    controls();
    showState(v);
    if (dialog.open && $('panel-title').textContent.startsWith('Tools')) dialog.close();
    if (v.s.key !== 'new') follow(v);
  } catch (err) {
    notice(err.message);
  } finally {
    approvalBusy = false;
    controls();
  }
}

function renderApprovalCard(container, v, compact) {
  const pending = v.run?.pending_approval;
  if (!pending) return;
  const card = element('div', null, 'card approval-card');
  const head = element('div', null, 'line');
  head.append(element('b', 'Approval required · ' + pending.tool));
  const badges = element('span', null, 'line');
  badges.append(element('span', pending.scope, 'pill warn'));
  if (pending.destructive) badges.append(element('span', 'Destructive', 'pill off'));
  head.append(badges);
  card.append(
    head,
    element('div', 'Working directory · ' + v.p.root, 'meta approval-root'),
    element('div', pending.reason, 'meta'),
    element('pre', pending.detail || pending.raw)
  );
  const actions = element('div', null, 'actions');
  const approve = button(approvalBusy ? 'Sending…' : 'Approve (' + pending.scope.toLowerCase() + ')', () => answerApproval(v, pending.qid, 'y'));
  approve.className = 'approve';
  const yoloBtn = (sessionPolicy(v) !== 'allow-explicit' && ['new', 'chat'].includes(v.s.id))
    ? button('Approve & enable YOLO', () => applySessionPolicy(v, 'allow-explicit'))
    : null;
  if (yoloBtn) yoloBtn.className = 'approve yolo';
  const deny = button('Deny', () => answerApproval(v, pending.qid, 'n'));
  deny.className = 'deny';
  approve.disabled = approvalBusy || v.run.state === 'stopping';
  if (yoloBtn) yoloBtn.disabled = approvalBusy || v.run.state === 'stopping';
  deny.disabled = approvalBusy || v.run.state === 'stopping';
  actions.append(approve, deny);
  if (yoloBtn) actions.append(yoloBtn);
  card.append(actions);
  if (compact) container.replaceChildren(card);
  else container.append(card);
}

async function answerApproval(v, qid, decision) {
  if (approvalBusy) return;
  approvalBusy = true;
  renderApprovalDock(v);
  try {
    await api('approval', {project: v.p.id, key: v.s.key, session: v.s.id, qid}, decision);
    notice(decision === 'y' ? 'Approval granted · resuming…' : 'Approval denied · settling…');
    if (dialog.open && $('panel-title').textContent.startsWith('Tools')) inspect(true);
  } catch (err) {
    notice(err.message);
  } finally {
    approvalBusy = false;
    follow(v);
  }
}

function renderApprovalDock(v) {
  const box = $('approval');
  if (v !== view) return;
  if (!v?.run?.pending_approval) {
    v.approvalKey = null;
    box.hidden = true;
    box.replaceChildren();
    updateJumpBottom();
    return;
  }
  const scroll = $('scroll');
  // Keep the focused button mounted when polling returns the same question.
  const key = JSON.stringify([v.run.run, v.run.pending_approval, sessionPolicy(v), approvalBusy, v.run.state]);
  if (!box.hidden && v.approvalKey === key) return;
  v.approvalKey = key;
  const wasHidden = box.hidden;
  const nearBottom = !v.items.length || scroll.scrollHeight - scroll.scrollTop - scroll.clientHeight < 180;
  box.hidden = false;
  renderApprovalCard(box, v, true);
  if (wasHidden && nearBottom) {
    scroll.scrollTop = scroll.scrollHeight;
  }
  updateJumpBottom();
}

// Only the host's verified edit receipts establish authorship. Never
// reconstruct a historical patch from the current index or tool arguments.
function renderEdits(card, items) {
  const paths = new Set();
  for (const {tag, text, event} of items) {
    if (tag !== 'eve/edit-receipt-v0') continue;
    let receipt;
    try { receipt = JSON.parse(text); } catch { continue; }
    const {path, before, after, call} = receipt || {};
    if (![path, before, after, call].every(s => typeof s === 'string' && s.length <= 4096) || !path || before === after) continue;
    paths.add(path);
    const lines = s => s ? s.replace(/\n$/, '').split('\n') : [];
    const oldLines = lines(before), newLines = lines(after);
    const block = element('details', null, 'edit-receipt');
    block.append(element('summary', `${path} · +${newLines.length} −${oldLines.length} · #${event.sequence}`),
      element('div', `Verified replacement · ${call} · excerpt, not whole file`, 'meta'),
      element('pre', [...oldLines.map(s => '- ' + s), ...newLines.map(s => '+ ' + s)].join('\n')));
    card.append(block);
  }
  card.append(element('div', (paths.size ? `Verified files: ${paths.size}` : 'No verified edits recorded') + ' · Other effects unknown', 'meta'));
}

/**
 * The trace lens: one kind, one substring, applied inside the selected turn.
 *
 * Kept across turns on purpose — clicking through markers to compare two runs
 * should not make you retype the filter. The host applies it, so the panel can
 * never show a fact from another project, chat or session even if the client
 * asks with strange parameters.
 */
const traceLens = {kind: '', text: ''};
const TRACE_KINDS = [
  ['', 'All kinds'],
  ['tool', 'Tools'],
  ['settled', 'Results'],
  ['approval', 'Approvals'],
  ['edit', 'Edits'],
  ['provider', 'Providers']
];

function traceDetail(fact) {
  if (fact.kind === 'edit') return `${fact.path} · ${fact.call}`;
  if (fact.kind === 'tool') return `${fact.tool} · ${fact.arguments || '{}'}`;
  if (fact.kind === 'provider') return `${fact.provider} · ${fact.model}`;
  if (fact.kind === 'approval') return `${fact.decision} · ${fact.tool}`;
  return fact.outcome || '';
}

// A filtered trace is still a trace: every visible frame keeps its sequence
// number, and the ones the lens hides are counted rather than dropped.
function tracePanel(card, turn) {
  const box = element('details', null, 'trace-facts');
  const summary = element('summary', 'Recorded trace · loading…');
  const bar = element('div', null, 'trace-filter');
  const kind = element('select', null, 'trace-kind');
  kind.setAttribute('aria-label', 'Filter trace by kind');
  for (const [value, labelText] of TRACE_KINDS) {
    const option = element('option', labelText);
    option.value = value;
    kind.append(option);
  }
  kind.value = traceLens.kind;
  const text = element('input', null, 'trace-text');
  text.type = 'search';
  text.placeholder = 'Filter this turn’s facts…';
  text.setAttribute('aria-label', 'Filter trace by text');
  text.value = traceLens.text;
  bar.append(kind, text);
  const count = element('div', null, 'trace-count');
  const rows = element('div', null, 'trace-rows');
  box.append(summary, bar, count, rows);
  // A lens you cannot see is a lens that looks broken: once one is set, the
  // frames it kept are already on screen when you move to another turn.
  box.open = Boolean(traceLens.kind || traceLens.text);
  card.insertBefore(box, card.children[card.children.length - 1]);

  const load = async () => {
    const query = {project: view.p.id, key: view.s.key, session: view.s.id};
    if (traceLens.kind) query.kind = traceLens.kind;
    const needle = traceLens.text.trim();
    if (needle) query.text = needle;
    try {
      const trace = await api('trace', query);
      const row = trace.turns?.find(item => item.sequence === turn.sequence);
      if (!box.isConnected) return;
      if (!row) {
        summary.textContent = 'Recorded trace · no records for this turn';
        count.textContent = '';
        rows.replaceChildren();
        return;
      }
      const total = row.matched + row.hidden;
      const filtered = Boolean(trace.filtered);
      summary.textContent = 'Recorded trace · ' + (filtered ? `${row.facts.length} of ${total} facts` : `${total} facts`)
        + (row.truncated ? ' · truncated' : '');
      const scope = `You #${turn.number}`;
      if (filtered && !row.facts.length) {
        count.textContent = `No facts in ${scope} match this filter · ${row.hidden} hidden by it`;
        count.append(button('Clear filter', () => {
          traceLens.kind = '';
          traceLens.text = '';
          kind.value = '';
          text.value = '';
          load();
        }));
      } else if (filtered) {
        count.textContent = `${row.facts.length} of ${total} facts in ${scope} · ${row.hidden} hidden by the filter`;
      } else {
        count.textContent = row.facts.length === total
          ? `${total} facts in ${scope}`
          : `${row.facts.length} of ${total} facts in ${scope} · ${total - row.facts.length} over the display bound`;
      }
      rows.replaceChildren();
      for (const fact of row.facts) {
        rows.append(element('div', `#${fact.sequence} · ${fact.kind || 'fact'} · ${traceDetail(fact)}`, 'meta trace-fact'));
      }
    } catch (err) {
      if (!box.isConnected) return;
      summary.textContent = 'Recorded trace · unavailable';
      count.textContent = '';
      rows.replaceChildren(element('div', err.message, 'meta'));
    }
  };

  kind.onchange = () => { traceLens.kind = kind.value; load(); };
  let pending = 0;
  text.oninput = () => {
    clearTimeout(pending);
    pending = setTimeout(() => { traceLens.text = text.value; load(); }, 220);
  };
  load();
}

function inspect(tools, selectedTurn = null) {
  openSettings(tools ? 'tools' : 'journal', selectedTurn ? 'Activity · You #' + selectedTurn.number : tools ? 'Tools & approvals' : 'Activity');
  if (tools) {
    const curPolicy = sessionPolicy(view);
    const meta = policyMeta(curPolicy);
    const policyCard = element('div', null, 'card policy-card');
    const pHead = element('div', null, 'line');
    pHead.append(element('b', 'Tool execution policy'), element('span', meta.fullLabel, 'pill policy-label'));
    policyCard.append(pHead, element('div', meta.desc, 'meta'));
    if (isRunning(view)) policyCard.append(element('p', view.run.next_policy
      ? 'Next turn · ' + policyMeta(view.run.next_policy).shortLabel
      : 'Changing to Ask or Deny stops this run. Enabling YOLO approves the current request and applies to future turns.'));
    if (['new', 'chat'].includes(view.s.id)) {
      const opts = element('div', null, 'policy-options');
      for (const [code, labelText] of [
        ['allow-explicit', 'YOLO · Allow tools'],
        ['ask', 'Ask before tools'],
        ['deny', 'Deny tools']
      ]) {
        const b = button(labelText, () => applySessionPolicy(view, code));
        if (curPolicy === code) b.className = 'selected';
        b.disabled = approvalBusy || sending || view.run.state === 'stopping';
        opts.append(b);
      }
      policyCard.append(opts);
    }
    policyCard.append(element('div', 'Profile default: ' + policyMeta(profilePolicy()).shortLabel + ' · Current session: ' + policyMeta(sessionPolicy(view)).shortLabel, 'meta policy-context'));
    policyCard.append(element('div', 'Tools run with your account permissions and may change files outside this project.', 'meta'));
    panel.append(policyCard);

    if (view.run?.pending_approval) renderApprovalCard(panel, view, false);
    panel.append(button('View activity →', () => inspect(false)));
    return;
  }
  const selectedIndex = selectedTurn ? view.turns.indexOf(selectedTurn) : -1;
  const startSequence = selectedTurn?.sequence || 0;
  const nextSequence = selectedIndex >= 0 ? (view.turns[selectedIndex + 1]?.sequence || Number.MAX_SAFE_INTEGER) : Number.MAX_SAFE_INTEGER;
  const scopedItems = selectedTurn ? view.items.filter(item => item.event.sequence >= startSequence && item.event.sequence < nextSequence) : view.items;
  if (selectedTurn) {
    const turnCard = element('div', null, 'card turn-trace-header');
    turnCard.append(element('div', 'You #' + selectedTurn.number, 'line'));
    turnCard.append(element('p', selectedTurn.text || 'Prompt text unavailable', 'meta'));
    turnCard.append(element('div', scopedItems.length + ' journal records · ' + (scopedItems.filter(item => item.event.call).length || 0) + ' tool records', 'meta'));
    turnCard.append(button('Workers & tasks', () => openBoard(selectedTurn)));
    renderEdits(turnCard, scopedItems);
    // Prefer the journal-backed trace projection for historical attribution;
    // the live Activity stream remains a bounded display fallback.
    tracePanel(turnCard, selectedTurn);
    const owner = view;
    turnCard.append(button('Current unstaged diff · all authors', async () => {
      try {
        const diff = await api('changes', {project: owner.p.id, view: 'unstaged'});
        if (owner === view && turnCard.isConnected && dialog.open) artifact(diff.text, 'diff', 'Current unstaged changes · all authors');
      } catch (err) { turnCard.append(element('p', err.message)); }
    }));
    panel.append(turnCard);
  }
  if (selectedTurn && !scopedItems.length) panel.append(element('p', 'No recorded activity for this turn yet.'));
  if (!selectedTurn && (composerState(view) === 'failed' || view.phase === 'FAILED')) {
    const failure = element('div', failureMessage(view.run), 'card provider-error');
    const acts = element('div', null, 'actions');
    const last = sessionStorage.getItem(keyFor('last', view.p.id, view.s.key));
    if (last && !input.value) acts.append(button('Restore prompt', () => insert(last)));
    acts.append(button(view.run.category === 'policy_save' ? 'Open policy' : 'Open models',
      () => (view.run.category === 'policy_save' ? openSettings('tools', 'Tools & approvals') : openModelPicker())));
    failure.append(acts);
    panel.append(failure);
  }
  if (!view.items.length) panel.append(element('p', 'No activity yet.'));
  for (const item of [...scopedItems].reverse()) panel.append(activity(item, true));
}
$('journal').onclick = () => { toggleMoreMenu(false); inspect(false); };
$('tools').onclick = () => { toggleMoreMenu(false); inspect(true); };
function boardRecord(task) {
  const parts = [`Revision ${task.revision}`, `attempt ${task.attempt}`, task.state];
  if (task.child_key) parts.push(`${task.child_key} / ${task.child_session}`);
  if (task.event_end) parts.push(`Events (${task.event_start}, ${task.event_end}]`);
  parts.push(task.evidence ? `Evidence #${task.evidence}` : 'No evidence recorded');
  if (task.reason) parts.push(task.reason);
  if (task.rationale) parts.push('Rationale: ' + task.rationale);
  return element('p', parts.join(' · '), 'meta');
}

function boardField(parent, name, title, options) {
  const label = element('label', title + ' ');
  const field = element(options ? 'select' : 'input');
  field.name = name;
  field.required = true;
  if (options) {
    for (const [value, text] of options) field.add(new Option(text, value));
  } else field.maxLength = 3000;
  label.append(field);
  parent.append(label);
  return field;
}

function boardTask(task, writable, request) {
  const {id, revision, attempt, state} = task;
  const card = element('div', null, 'card board-task');
  card.append(element('b', `Task #${id} · ${state} · ${task.brief}`),
    element('p', `Prompt event #${task.turn} · Gate: ${task.gate}`),
    element('p', 'Acceptance criteria: ' + task.criteria), boardRecord(task));
  const history = element('details');
  history.append(element('summary', 'Evidence & history'));
  for (const row of task.history) history.append(boardRecord(row));
  card.append(history);
  if (!writable) return card;
  const actions = element('div', null, 'actions');
  const apply = (action, extra) => request({action, id, revision, attempt, ...extra});
  if (state === 'queued') actions.append(button('Start', () => apply('start')));
  if (state === 'running') actions.append(button('Stop', () => apply('stop')));
  if (state === 'interrupted') actions.append(button('Resume', () => apply('resume')));
  if (['failed', 'interrupted', 'blocked', 'rejected', 'partial'].includes(state)) {
    actions.append(button('Retry', () => apply('retry')));
  }
  if (state === 'review') {
    const rationale = boardField(card, 'rationale', 'Review rationale');
    for (const verdict of ['Approve', 'Reject']) {
      actions.append(button(verdict, () => {
        rationale.value = rationale.value.trim();
        if (rationale.reportValidity()) apply('review', {verdict: verdict.toLowerCase(), rationale: rationale.value});
      }));
    }
  }
  if (actions.childElementCount) card.append(actions);
  return card;
}

$('about').onclick = () => openAbout();

/**
 * About: what this is, which build, and where the rest lives.
 *
 * The row that matters is the folder: a session runs with the operator's
 * own authority in one directory, so naming it here is the honest answer
 * to "what am I actually talking to?". Everything else is a link, because
 * a stale copy of the docs inline would be worse than none.
 */
function openAbout() {
  toggleMoreMenu(false);
  openSettings('about', 'About');
  const v = view;
  const rows = [
    ['Version', workspace.version || 'development build'],
    ['Folder', v.p.root],
    ['Journal', v.s.key === 'new' ? 'not created until the first message' : v.s.key],
    ['Model', resolvedActiveModel(v).label],
    ['Runs', workspace.demo ? 'demo mode (local echo, no provider called)' : 'local · your provider, your key'],
    ['Context', '/recall reads the whole session · --context summary compresses · --baseline compares'],
    ['Storage', 'every journal, artifact and profile stays on this machine'],
    ['License', 'MIT']
  ];
  const list = element('dl', null, 'about-rows');
  for (const [term, value] of rows) {
    list.append(element('dt', term), element('dd', value));
  }
  panel.append(
    element('p', 'Wisp is a local coding harness: a durable journal per chat, tools that ask before they act, and a browser companion that ships in the binary. When a session grows long, the memory policy is yours to name — read all of it, compress it on purpose, or compare the two.', 'about-lede'),
    list,
    element('p', 'Tools run with your own authority in the folder above. There is no sandbox and no telemetry: nothing leaves this machine except the model calls you configure.', 'meta')
  );
  const links = element('div', null, 'actions');
  for (const [label, href] of [
    ['Source, issues & release notes', 'https://github.com/ilrien/wisp'],
    ['Design docs', 'https://github.com/ilrien/wisp/tree/main/docs/design'],
    ['Recall & the contest write-up', 'https://github.com/ilrien/wisp/blob/main/docs/contest/entry-readme.md']
  ]) {
    const a = element('a', label, 'about-link');
    a.href = href;
    a.rel = 'noreferrer noopener';
    a.target = '_blank';
    links.append(a);
  }
  panel.append(links);
}

$('board').onclick = () => openBoard();
function openBoard(selectedTurn) {
  toggleMoreMenu(false);
  const v = view;
  const query = {project: v.p.id, key: v.s.key, session: v.s.id};
  openSettings('board', 'Workers & tasks');
  const refresh = button('Refresh board', () => request());
  const status = element('p');
  status.setAttribute('role', 'status');
  const list = element('div');
  panel.append(element('p', 'Durable handoff journal', 'meta'), refresh, status);
  // Only ordinary user notes are valid parent events, not steering messages.
  const prompts = new Set(v.items.filter(i => i.tag === 'eve/chat-user-v0').map(i => i.event.sequence));
  const turns = v.turns.filter(t => t.sequence && prompts.has(t.sequence));
  const writable = query.session === 'chat' && !direct(v.p) && !query.key.startsWith('.wisp-chat-board-');
  const form = element('form', null, 'card profile-form');
  if (!turns.length) {
    panel.append(element('p', 'No prompt turn yet. Send a message in a regular chat first.'));
  } else if (!writable) {
    panel.append(element('p', 'Select a regular chat to create tasks.'));
  } else {
    form.append(element('b', 'Create a task · queued until you start it'));
    const turn = boardField(form, 'turn', 'Linked prompt', turns.map(t => [t.sequence, `You #${t.number} · ${t.text}`]));
    const current = selectedTurn || turns.find(t => t.mark === v.mapCurrent) || turns.at(-1);
    turn.value = String(current.sequence);
    if (!turn.value) turn.add(new Option('Select a prompt (steering cannot be linked)', '', true, true), 0);
    boardField(form, 'brief', 'Brief');
    boardField(form, 'criteria', 'Acceptance criteria');
    boardField(form, 'gate', 'Review gate', [['human','Human'], ['none','None'], ['tests','Tests'], ['diff','Diff']]);
    form.append(element('button', 'Create task'));
    form.onsubmit = e => {
      e.preventDefault();
      request({...Object.fromEntries(new FormData(form)), action: 'create', turn: Number(turn.value)});
    };
    panel.append(form);
  }
  panel.append(list);
  async function request(body) {
    if (refresh.disabled || view !== v) return;
    refresh.disabled = form.inert = list.inert = true;
    status.textContent = body ? 'Saving…' : 'Loading…';
    try {
      const board = await api('board', query, JSON.stringify(body));
      if (!list.isConnected || view !== v) return;
      list.replaceChildren();
      if (body?.action === 'create') {
        form.elements.brief.value = form.elements.criteria.value = '';
      }
      for (const task of board.tasks) list.append(boardTask(task, writable, request));
      list.append(element('h3', 'Worker handoffs'));
      if (!board.workers.length) list.append(element('p', 'No worker tasks recorded for this session.'));
      for (const worker of board.workers) {
        const card = element('div', null, 'card worker-card');
        card.append(element('div', worker.child_session + ' · ' + worker.state, 'line'));
        if (worker.summary) card.append(element('p', worker.summary));
        if (worker.reason) card.append(element('p', worker.reason, 'meta'));
        card.append(element('div', 'Review: ' + worker.review + ' · output: ' + worker.output_bytes + ' bytes', 'meta'));
        list.append(card);
      }
      status.textContent = `${board.tasks.length} durable tasks · Refresh for worker updates.`;
      form.inert = list.inert = false;
    } catch (err) {
      status.textContent = `${err.message}. Board may be stale. Refresh before retrying.`;
    } finally {
      refresh.disabled = false;
    }
  }
  request();
}
$('more').onclick = () => {
  toggleMoreMenu();
  if (!$('more-menu').hidden) $('more-menu').querySelector('button:enabled').focus({preventScroll:true});
};
$('more-menu').onkeydown = e => {
  if (!['ArrowUp', 'ArrowDown', 'End', 'Home'].includes(e.key)) return;
  e.preventDefault();
  const items = Array.from($('more-menu').querySelectorAll('button:enabled'));
  const index = items.indexOf(document.activeElement);
  items[e.key === 'Home' ? 0 : e.key === 'End' ? items.length - 1 :
    (index + (e.key === 'ArrowUp' ? -1 : 1) + items.length) % items.length].focus();
};
$('more-menu').onfocusout = e => {
  if (e.relatedTarget && e.relatedTarget !== $('more') && !$('more-menu').contains(e.relatedTarget)) toggleMoreMenu(false);
};


async function openExtensions() {
  const {p, s} = view;
  openSettings('extensions', 'Extensions');
  const content = element('div');
  panel.append(content);
  content.append(element('p', 'Loading declared contributions…'));
  try {
    const data = await api('extensions', {project: p.id, key: s.key, session: s.id});
    content.replaceChildren(
      element('p', 'Schema ' + data.schema + ' v' + data.version + ' · trust ' + data.trust + ' · host renders validated text only (no custom HTML or scripts).')
    );
    if (!data.items.length) {
      content.append(element('p', 'No contributions registered for this project.'));
      return;
    }
    for (const item of data.items) {
      const card = element('div', null, 'card');
      const top = element('div', null, 'line');
      top.append(element('b', item.title || item.id));
      const badge = element('span', item.available ? 'Available' : 'Unavailable', item.available ? 'pill ok' : 'pill off');
      top.append(badge);
      card.append(
        top,
        element('div', 'Owner: ' + item.owner + ' · Kind: ' + item.kind + ' · Capability: ' + item.capability, 'meta')
      );
      if (item.available) {
        if (item.body) card.append(element('pre', item.body));
      } else {
        card.append(element('p', item.reason || 'Unavailable in this surface'));
      }
      content.append(card);
    }
  } catch (err) {
    content.replaceChildren(element('p', err.message));
  }
}
$('extensions').onclick = () => { toggleMoreMenu(false); openExtensions(); };

async function refreshContribStrip(v) {
  const strip = $('contrib-strip');
  try {
    const data = await api('extensions', {project: v.p.id, key: v.s.key, session: v.s.id});
    if (view !== v) return;
    strip.replaceChildren();
    const badges = data.items.filter(item => item.kind === 'status-item');
    for (const item of badges.slice(0, 4)) {
      strip.append(element('span', item.available ? item.title : item.title + ' (unavailable)', item.available ? 'pill ok' : 'pill off'));
    }
    strip.hidden = !strip.childElementCount;
  } catch {
    if (view === v) strip.hidden = true;
  }
}

async function branchAt(v, seq) {
  if (sending) return;
  sending = true; controls(); notice('Creating branch…');
  try {
    const res = await api('branch', {project: v.p.id, key: v.s.key, session: v.s.id, upto: String(seq)}, '');
    await load({project: v.p.id, session: res.key}, 'pushState');
    if (view) {
      view.flash = 'Branched through #' + res.upto + ' · source unchanged';
      showState(view);
    }
  } catch (err) {
    notice(err.message);
  } finally {
    sending = false; controls();
  }
}

function precedingUserPrompt(v, beforeSeq) {
  let latest = '';
  for (const item of v.items) {
    if (item.event.sequence && beforeSeq && item.event.sequence >= beforeSeq) break;
    if (item.tag === 'eve/chat-user-v0') latest = item.text;
    else if (item.tag === 'eve/chat-steer-v0') latest = item.text.slice(item.text.indexOf('\n') + 1);
  }
  return latest;
}

function appendEvent(v, event) {
  if (event.sequence && event.sequence <= v.after) return;
  if (!event.sequence) {
    const key = v.after + ':' + event.payload;
    if (v.notices.has(key)) return;
    v.notices.add(key);
  }
  v.after = Math.max(v.after, event.sequence);
  const item = decode(event), {tag, fact, text} = item;
  v.items.push(item);
  if (fact?.phase) {
    v.phase = fact.phase;
    const turn = v.turns.at(-1);
    if (turn && ['FAILED','DONE','WAITING_FOR_HUMAN'].includes(v.phase)) {
      turn.state = {FAILED:'failed', DONE:'completed', WAITING_FOR_HUMAN:'waiting'}[v.phase];
    }
    return;
  }
  if (tag === 'eve/loop-turn-v0' || event.kind === 'usage') return;
  const user = tag === 'eve/chat-user-v0' || tag === 'eve/chat-steer-v0';
  if (user || (event.kind === 'message' && !event.call)) {
    const body = tag === 'eve/chat-steer-v0' ? text.slice(text.indexOf('\n') + 1) : text;
    if (!user && !body.trim()) {
      $('stage').classList.remove('empty');
      updateJumpBottom();
      return;
    }
    const article = element('article', null, user ? 'user' : 'assistant');
    article.dataset.seq = String(event.sequence || 0);
    article.setAttribute('aria-label', user ? 'You' : 'Wisp');
    if (user) {
      const meta = element('div', null, 'turn-meta');
      v.turns.push({node:meta, sequence:event.sequence || 0, text:body.replace(/\s+/g,' ').trim().slice(0,100), state:'prompt', number:v.turns.length + 1});
      const who = element('span', null, 'turn-who user');
      who.append(element('span', null, 'turn-sq'), element('span', 'You'), element('span', '#' + v.turns.length, 'prompt-number'));
      const metaBtns = element('span', null, 'turn-meta-actions');
      // The prompt's own actions match the reply's: an icon and a word,
      // so the two rows read as the same control strip instead of one
      // toolbar and one line of links.
      metaBtns.append(
        actionButton('Copy', 'M3 5.5h10v11H3zM7 3.5h10v11', () => copy(body).click(), 'Copy prompt'),
        actionButton('Edit in draft', 'M3 16.5 4 13l8.5-8.5 3 3L7 16l-4 .5z', () => {
          input.value = body;
          input.dispatchEvent(new Event('input'));
          input.focus();
        }, 'Edit this prompt in the composer')
      );
      meta.append(who, metaBtns);
      $('events').append(meta);
      // Preserve exact article.user.textContent contract.
      article.textContent = body;
      $('events').append(article);
      if (!prefs(v.p, v.s).name && /^chat(-\d+)?$/.test(v.s.title)) {
        persistPref(v.p, v.s, {name: body.trim().split('\n')[0].slice(0, 54)});
      }
    } else {
      const head = element('div', null, 'turn-head');
      const headLeft = element('span', null, 'turn-head-left');
      const eveName = element('span', null, 'turn-who assistant');
      eveName.append(element('span', null, 'turn-sq'), element('span', 'Wisp'));
      headLeft.append(eveName);
      const modelBadge = workspace.demo ? 'Demo echo' :
        [v.s.provider ? providerShort(v.s.provider) : '', v.s.model].filter(Boolean).join(' · ');
      if (modelBadge) headLeft.append(element('span', modelBadge, 'turn-model'));
      head.append(headLeft);
      if (event.sequence) head.append(element('span', '#' + event.sequence, 'turn-seq'));
      $('events').append(head);

      markdown(article, body, true);

      const source = label(v.p, v.s) + ' · #' + event.sequence;
      const saveBtn = button('Save excerpt', async e => {
        const btn = e.currentTarget;
        btn.disabled = true;
        try {
          await api('sources', {project: v.p.id}, JSON.stringify({
            op: 'save',
            source,
            session: v.s.key,
            sequence: event.sequence,
            text: body.slice(0, 4000)
          }));
          btn.textContent = body.length > 4000 ? 'Saved first 4,000 characters' : 'Saved to project';
        } catch (err) {
          btn.textContent = 'Save failed';
          notice(err.message);
        } finally {
          btn.disabled = false;
        }
      });

      const actions = element('div', null, 'turn-actions');
      actions.append(
        actionButton('Copy', 'M3 5.5h10v11H3zM7 3.5h10v11', () => copy(body).click(), 'Copy reply'),
        actionButton('Preview', 'M2.5 4.5h15v11h-15zM6 8l2.5 2.5L6 13M10.5 13h4', () => artifact(body, 'markdown', source), 'Preview reply'),
        (() => { saveBtn.classList.add('icon-action'); saveBtn.prepend(svgEl('0 0 20 20', 14, 14, [{d:'M4 3.5h9l3 3v10H4zM7 3.5v5h6v-5M7 13h6',fill:'none',stroke:'currentColor','stroke-width':1.5,'stroke-linejoin':'round'}])); saveBtn.setAttribute('aria-label','Save excerpt'); saveBtn.title='Save excerpt'; return saveBtn; })()
      );
      if (!direct(v.p)) {
        actions.append(actionButton('New chat from reply', 'M10 2v16M2 10h16', () => {
          if (sending) return;
          select(v.p, 'new');
          try { insert('Context from ' + source + '\n' + body.slice(0, 1800) + '\n\n'); }
          catch (err) { notice(err.message, () => input.focus()); }
        }, 'New chat from reply'));
        if (event.sequence > 0) {
          actions.append(actionButton('Branch here', 'M4 4h7v7H4zM9 11l7 7M12 18h4v-4', () => branchAt(v, event.sequence), 'Branch from this turn'));
        }
      }
      const prevPrompt = precedingUserPrompt(v, event.sequence);
      if (prevPrompt) {
        actions.append(actionButton('Retry prompt', 'M3 4v5h5M4.1 14.5A7 7 0 1 0 4 9', () => {
          if (isRunning(v) || sending || !['new', 'chat'].includes(v.s.id)) return;
          input.value = prevPrompt;
          input.dispatchEvent(new Event('input'));
          input.focus();
          notice('Prompt loaded into composer · press Enter to resend');
        }, 'Retry prompt'));
      }
      article.append(actions);
      $('events').append(article);
    }

    if (v.focusSeq && event.sequence === v.focusSeq) {
      article.classList.add('hit');
      article.scrollIntoView({block: 'center'});
      v.focusSeq = 0;
    }
  } else {
    const turn = v.turns.at(-1);
    if (turn && (tag === 'eve/provider-failure-v0' || activityStatus(item) === 'failed')) turn.state = 'failed';
    const call = event.call || fact?.call;
    if (tag === 'eve/provider-failure-v0' && fact) {
      const card = element('div', null, 'card provider-error');
      card.dataset.seq = String(event.sequence || 0);
      const head = element('div', null, 'line');
      head.append(element('b', 'Provider error · ' + (fact.provider || 'provider')));
      if (event.sequence) head.append(element('span', '#' + event.sequence, 'turn-seq'));
      const detailText = fact.detail || fact.class || 'Provider request failed';
      card.append(head, element('p', detailText));
      if (fact.raw && fact.raw.trim() && fact.raw.trim() !== detailText) {
        const rawDetails = element('details');
        rawDetails.append(element('summary', 'Upstream response'), element('pre', fact.raw.trim()));
        card.append(rawDetails);
      }
      const actions = element('div', null, 'actions');
      const cfgOpts = fact.provider ? {provider: fact.provider, editAuth: true} : {};
      actions.append(
        button('Configure provider', () => openModelPicker(cfgOpts)),
        button('Switch model', () => openModelPicker()),
        copy(fact.raw || detailText)
      );
      card.append(actions);
      $('events').append(card);
    } else if (call) {
      if (!v.calls.has(call)) {
        const group = element('details');
        group.append(element('summary', call + ' · Tool activity'));
        $('events').append(group);
        v.calls.set(call, group);
      }
      const group = v.calls.get(call);
      const status = activityStatus(item);
      if (status) group.dataset.status = status;
      group.firstChild.textContent = describe(item);
      group.append(activity(item));
    } else {
      const node = activity(item);
      node.dataset.seq = String(event.sequence || 0);
      $('events').append(node);
    }
  }
  $('stage').classList.remove('empty');
  updateJumpBottom();
}

function composerState(v) {
  if (sending) return 'sending';
  if (v.run.state === 'partial' || v.run.state === 'interrupted') return v.run.state;
  if (v.run?.pending_approval || (!isRunning(v) && v.phase === 'WAITING_FOR_HUMAN' && v.run.state === 'idle')) return 'waiting';
  if (isRunning(v)) return 'running';
  if (v.run.state === 'failed' || v.phase === 'FAILED') return 'failed';
  if (v.run.state === 'completed' || v.phase === 'DONE') return 'completed';
  return 'idle';
}

function updateByteMeter() {
  const len = bytes(input.value);
  const meter = $('byte-meter');
  if (len >= 4096) {
    meter.hidden = false;
    meter.textContent = len.toLocaleString() + ' / 8,192 B';
    meter.className = 'byte-meter' + (len > 8192 ? ' over' : len >= 7000 ? ' warn' : '');
  } else {
    meter.hidden = true;
  }
}

function updateSettingsPolicy(v) {
  const meta = policyMeta(sessionPolicy(v));
  $('settings').dataset.policy = meta.code;
  $('settings').title = 'Settings · ' + meta.fullLabel;
  $('tools').dataset.mode = meta.shortLabel;
  $('tools').setAttribute('aria-label', 'Tools & approvals · ' + meta.shortLabel);
}

// One stop per submitted prompt. Keep button nodes stable while following a run.
const historyPane = $('scroll'), timeline = $('timeline');
const turnNames = {prompt:'Sent', completed:'Completed', running:'Working', sending:'Sending',
  waiting:'Approval needed', failed:'Failed', partial:'Partial reply', interrupted:'Interrupted'};
const promptPreview = $('prompt-preview');
function previewPrompt(mark) {
  promptPreview.hidden = !mark;
  if (!mark) return;
  promptPreview.textContent = mark.getAttribute('aria-label');
  const rect = mark.getBoundingClientRect();
  const pane = timeline.parentElement.getBoundingClientRect();
  const y = rect.top - pane.top + (rect.height - promptPreview.offsetHeight) / 2;
  promptPreview.style.top = Math.max(0, Math.min(y, pane.height - promptPreview.offsetHeight)) + 'px';
}
timeline.onpointerleave = timeline.onfocusout = timeline.onscroll = () => previewPrompt(null);
let mapFrame = 0;
function queueMap() {
  if (!mapFrame) mapFrame = requestAnimationFrame(() => {
    mapFrame = 0;
    if (!view) return;
    const {turns} = view;
    const range = historyPane.scrollHeight - historyPane.clientHeight;
    // Keep the first prompt visible as a useful breakpoint. The marker is
    // meaningful as soon as a message has been sent, even before a second
    // turn creates a range to navigate between.
    timeline.hidden = !turns.length;
    if (timeline.hidden) return previewPrompt(null);
    const top = historyPane.getBoundingClientRect().top;
    const anchor = Math.min(historyPane.clientHeight * 0.28, 120);
    let low = 0, high = turns.length;
    while (low < high) {
      const mid = (low + high) >> 1;
      if (turns[mid].node.getBoundingClientRect().top <= top + anchor) low = mid + 1;
      else high = mid;
    }
    const current = range - historyPane.scrollTop < 2 ? turns.length - 1 : Math.max(0, low - 1);
    const last = turns.at(-1);
    const status = composerState(view);
    const state = status === 'idle' ? last.state : status;
    if (timeline.childElementCount !== turns.length || view.mapState !== state) {
      const start = Math.max(0, timeline.childElementCount - 1);
      for (let i = start; i < turns.length; i++) {
        const turn = turns[i];
        if (!turn.mark) {
          turn.mark = button(null, () => {
            previewPrompt(null);
            view.autoScroll = false;
            view.focusSeq = 0;
            turn.node.scrollIntoView({block:'start'});
            inspect(false, turn);
            queueMap();
          });
          turn.mark.append(element('span', String(i + 1), 'timeline-index'));
          turn.mark.onpointerenter = turn.mark.onfocus = () => previewPrompt(turn.mark);
          turn.mark.tabIndex = -1;
          timeline.append(turn.mark);
        }
        const kind = turn === last ? state : turn.state;
        turn.mark.dataset.state = kind;
        turn.mark.setAttribute('aria-label', 'You #' + (i+1) + ' · ' + (turnNames[kind] || 'Sent') + ' · ' + turn.text);
      }
      view.mapState = state;
    }
    const mark = turns[current].mark;
    if (view.mapCurrent !== mark) {
      if (view.mapCurrent) {
        view.mapCurrent.removeAttribute('aria-current');
        view.mapCurrent.tabIndex = -1;
      }
      mark.setAttribute('aria-current', 'true');
      mark.tabIndex = 0;
      view.mapCurrent = mark;
      if (!timeline.contains(document.activeElement)) {
        timeline.scrollTop = mark.offsetTop - timeline.clientHeight / 2;
      }
    }
  });
}
timeline.onkeydown = e => {
  if (e.key === 'Escape') return previewPrompt(null);
  const next = {ArrowDown:e.target.nextElementSibling, ArrowUp:e.target.previousElementSibling,
    Home:timeline.firstElementChild, End:timeline.lastElementChild}[e.key];
  if (next?.focus) { e.preventDefault(); next.focus(); }
};
const mapResize = new ResizeObserver(queueMap);
mapResize.observe(historyPane);
mapResize.observe($('events'));

function updateJumpBottom() {
  queueMap();
  const scroll = $('scroll');
  const dist = scroll.scrollHeight - scroll.scrollTop - scroll.clientHeight;
  $('jump-bottom').hidden = $('stage').classList.contains('empty') || dist <= (view?.autoScroll ? 140 : 2);
}

let programmaticScroll = false;
function scrollToBottom(v = view) {
  if (!v || v !== view || v.focusSeq || !v.autoScroll) return;
  const scroll = $('scroll');
  programmaticScroll = true;
  scroll.scrollTop = scroll.scrollHeight;
  requestAnimationFrame(() => {
    if (v === view && v.autoScroll && !v.focusSeq) {
      scroll.scrollTop = scroll.scrollHeight;
    }
    programmaticScroll = false;
    updateJumpBottom();
  });
}

$('scroll').addEventListener('scroll', () => {
  if (!programmaticScroll && view && !view.focusSeq) {
    const scroll = $('scroll');
    const dist = scroll.scrollHeight - scroll.scrollTop - scroll.clientHeight;
    if (dist <= 2) view.autoScroll = true;
    else if (dist > 120) view.autoScroll = false;
  }
  updateJumpBottom();
});
$('jump-bottom').onclick = () => {
  if (view) { view.focusSeq = 0; view.autoScroll = true; }
  scrollToBottom();
};

function renderLiveTurn(v) {
  const box = $('live-turn');
  if (!box) return;
  const activeRun = v && v === view && v.s.key !== 'new' && isRunning(v) && !v.run?.pending_approval;
  if (!activeRun) {
    box.hidden = true;
    box.replaceChildren();
    return;
  }
  // Keep the focused button mounted when polling returns the same question.
  const key = JSON.stringify([v.run.run, v.run.pending_approval, sessionPolicy(v), approvalBusy, v.run.state]);
  if (!box.hidden && v.approvalKey === key) return;
  v.approvalKey = key;
  const wasHidden = box.hidden;
  const active = resolvedActiveModel(v);
  const head = element('div', null, 'turn-head');
  const headLeft = element('span', null, 'turn-head-left');
  const who = element('span', null, 'turn-who assistant live');
  who.append(element('span', null, 'turn-sq'), element('span', 'Wisp'));
  headLeft.append(who);
  if (active.label) headLeft.append(element('span', active.label, 'turn-model'));
  head.append(headLeft, element('span', v.run.state === 'stopping' ? 'Stopping…' : 'Thinking…', 'turn-seq'));
  let liveText = v.run.state === 'stopping' ? 'Interrupting active run…' : 'Working in workspace…';
  for (const group of v.calls.values()) {
    if (group.dataset.status === 'running' && group.firstChild?.textContent) {
      liveText = 'Running ' + group.firstChild.textContent;
    }
  }
  const strip = element('div', liveText, 'live-turn-box');
  box.replaceChildren(head, strip);
  box.hidden = false;
  if (wasHidden) scrollToBottom(v);
}

function controls() {
  if (!view) return;
  const v = view, running = isRunning(v), readonly = !['new', 'chat'].includes(v.s.id);
  const disabled = readonly || sending || v.discovering;
  $('composer').dataset.state = composerState(v);
  input.disabled = disabled;
  $('attach').disabled = disabled;
  const sendBtn = $('send');
  sendBtn.replaceChildren(running
    ? svgEl('0 0 20 20', 14, 14, [{tag: 'rect', x: 5, y: 5, width: 10, height: 10, rx: 2, fill: 'currentColor'}])
    : svgEl('0 0 20 20', 16, 16, [{d: 'M10 15V5M5.5 9.5L10 5l4.5 4.5', fill: 'none', stroke: 'currentColor', 'stroke-width': '2', 'stroke-linecap': 'round', 'stroke-linejoin': 'round'}])
  );
  sendBtn.setAttribute('aria-label', running ? 'Stop run' : 'Send message');
  sendBtn.disabled = sending || (running ? v.run.state === 'stopping' :
    disabled || !v.ready || !input.value.trim() || bytes(input.value) > 8192);
  $('new-session').disabled = direct(v.p) || sending;
  if ($('more')) $('more').disabled = false;
  // Starter prompts without a provider are four dead ends; the first-run
  // card is the only useful thing on the screen until a model exists.
  $('suggestions').hidden = disabled || !!input.value || !$('first-run').hidden;
  updateByteMeter();
  updateSettingsPolicy(v);
  renderLiveTurn(v);
  updateJumpBottom();
}

/**
 * Every dead end in one voice: what happened, what it cost, what to do.
 *
 * Written as one table because they were written at different times and
 * had drifted into three registers — an apology, a shrug, and a
 * command. A failure the operator cannot act on is a bug report waiting
 * to happen, so each line ends in the action that resolves it.
 */
function failureMessage(run) {
  return ({
    session_locked: 'Another Wisp process is writing this journal · nothing was sent · close the other window, then retry.',
    provider: 'The provider refused the turn · the prompt was kept, not spent · check the key and model under Models.',
    startup: 'This journal could not be opened · nothing was sent · check the folder still exists, then reopen the chat.',
    execution: 'A tool call failed and the run stopped there · earlier calls stand · review Activity before rerunning.',
    policy_save: 'The approval policy did not save · the previous policy is still in force · set it again before sending.',
    output_limit: 'The reply hit the output limit · it is partial, not complete · review the changes, then continue.'
  })[run.category] || 'The run failed · see Activity for the last event · check provider settings if it repeats.';
}

function showState(v) {
  if (sending || v !== view) return;
  if (bytes(input.value) > 8192) return notice('Message exceeds 8,192 bytes.');
  if (v.run.next_policy && isRunning(v)) return notice(
    (v.run.state === 'stopping' ? 'Stopping…' : 'Working…') + ' · Next turn: ' + policyMeta(v.run.next_policy).shortLabel);
  if (v.run.state === 'stopping') return notice('Stopping…');
  if (v.run?.pending_approval) return notice();
  if (v.run.state === 'running') return notice('Working…');
  if (v.discovering) return notice('Opening journal…');
  if (v.s.id !== 'chat' && v.s.key !== 'new') return notice('Read-only journal');
  if (v.run.state === 'interrupted') return notice('Interrupted · review activity before resuming');
  if (v.run.category !== 'policy_save' && composerState(v) === 'failed') return notice();
  if (v.run.state === 'partial' || v.run.category === 'policy_save') {
    if (input.value && v.run.category !== 'policy_save') return notice();
    const last = sessionStorage.getItem(keyFor('last', v.p.id, v.s.key));
    return notice(failureMessage(v.run) + (last && !input.value ? ' Retry restores the prompt.' : ''),
      last && !input.value ? () => { input.value = last; input.dispatchEvent(new Event('input')); input.focus(); } : null);
  }
  if (v.phase === 'WAITING_FOR_HUMAN') return notice('Waiting for human input · check Activity');
  if (v.flash) return notice(v.flash);
  if (v.run.state === 'completed' || v.phase === 'DONE') return notice();
  notice(({RUNNING: 'Last journal state · running'})[v.phase] || '');
}

function schedule(v, ms) {
  clearTimeout(v.timer);
  if (view === v) v.timer = setTimeout(() => follow(v), ms);
}

async function follow(v) {
  if (view !== v || v.s.key === 'new') return;
  const epoch = ++v.epoch;
  const stale = () => v !== view || epoch !== v.epoch;
  const query = {project: v.p.id, key: v.s.key, session: v.s.id};
  try {
    const run = await api('run', query);
    if (stale()) return;
    v.run = run;
    if (run.active_policy) v.s.approval = run.active_policy;
    renderApprovalDock(v);
    if (v.discovering) {
      const fresh = await api('workspace');
      if (stale()) return;
      const project = fresh.projects.find(p => p.id === v.p.id);
      if (project?.sessions.some(s => s.key === v.s.key)) {
        workspace = fresh;
        select(project, v.s.key, 'replaceState');
        return;
      }
      if (!isRunning(v)) {
        const original = sessionStorage.getItem(keyFor('last', v.p.id, v.s.key));
        select(v.p, 'new', 'replaceState');
        if (original && !input.value) { input.value = original; input.dispatchEvent(new Event('input')); }
        notice('No journal created. ' + failureMessage(run), () => input.focus());
        return;
      }
      controls(); showState(v); schedule(v, 400);
      return;
    }
    if (v.after) query.after = v.after;
    const data = await api('events', query);
    if (stale()) return;
    const start = v.items.length;
    for (const event of data.events) appendEvent(v, event);
    const state = v.run.pending_approval ? 'waiting' : isRunning(v) ? run.state : ['failed','partial','interrupted'].includes(run.state) ? run.state : v.phase?.toLowerCase().replaceAll('_', ' ');
    if (prefs(v.p, v.s).state !== state || v.items.length !== start) {
      v.s.high_water = v.after;
      save({...prefs(v.p, v.s), state}, 'prefs', v.p.id, v.s.key);
      rail();
    }
    v.ready = !data.truncated;
    controls(); showState(v);
    scrollToBottom(v);
    updateJumpBottom();
    schedule(v, data.truncated ? 20 : isRunning(v) ? 250 : 2200);
  } catch (err) {
    if (stale()) return;
    v.ready = false; controls();
    notice(err.message, () => follow(v));
    schedule(v, 4000);
  }
}

function select(p, key, method = 'pushState', focusSeq = 0) {
  generation++;
  if (view) { clearTimeout(view.timer); view.epoch++; }
  toggleMoreMenu(false);
  if (dialog.open) dialog.close();
  if (mobile.matches) navigation(false);
  const existing = p.sessions.find(s => s.key === key);
  const s = existing || (key && key !== 'new' ? {key, id: 'chat', title: 'Opening chat…'} :
    (key !== 'new' || direct(p)) && sorted(p).find(item => !prefs(p, item).archived || direct(p))
    || {key: 'new', id: 'new', title: 'New chat'});
  view = {
    p, s,
    run: {state: 'idle', pending_approval: null},
    items: [], turns: [], after: 0, epoch: 0,
    calls: new Map(), notices: new Set(),
    discovering: !existing && !!key && key !== 'new',
    ready: s.key === 'new',
    autoScroll: !focusSeq,
    focusSeq
  };
  persistPref(p, null, {last: s.key, visited: Date.now()});
  history[method]({project: p.id, session: s.key}, '', location.pathname);
  $('events').replaceChildren();
  $('timeline').replaceChildren();
  $('timeline').hidden = true;
  $('approval').hidden = true;
  $('approval').replaceChildren();
  $('stage').classList.toggle('empty', s.key === 'new');
  $('search').value = '';
  archived = !!prefs(p, s).archived;
  input.value = sessionStorage.getItem(draft(view)) || '';
  rail();
  controls();
  notice(view.ready ? '' : 'Loading conversation…');
  refreshContribStrip(view);
  refreshModels(view);
  if (!view.ready) follow(view);
  else {
    maybeOfferSetup();
    if (!mobile.matches) input.focus();
  }
}

$('new-session').onclick = () => { select(view.p, 'new'); if (!dialog.open) input.focus(); };

input.oninput = () => {
  if (view) view.flash = '';
  sessionStorage.setItem(draft(view), input.value);
  controls();
  showState(view);
  if (mentionToken()) {
    clearTimeout(mentionState.timer);
    mentionState.timer = setTimeout(loadMentions, 120);
  } else {
    closeMentions();
  }
};

// DSH-015: `@` in the composer offers project files and recent chats.
//
// The picker only offers what the host will accept. Files come from
// /api/v0/mentions, which answers with names the resolver can inline
// (in root, not secret-shaped, not ignored by the project's own
// gitignore); chats come from the same answer, as the sibling sessions
// that resolver turns into a `<chat>` pointer rather than a transcript.
// Anything else is refused at submit with a message, so a candidate
// here is never a name that fails after the fact.
const mentionState = {node: null, items: [], index: 0, span: null, seq: 0, timer: 0, query: ''};

function mentionToken() {
  const caret = input.selectionStart;
  if (caret == null || caret !== input.selectionEnd) return null;
  const before = input.value.slice(0, caret);
  const at = before.lastIndexOf('@');
  if (at < 0) return null;
  if (at > 0 && !/\s/.test(before[at - 1])) return null;
  // A quoted reference may hold spaces, so it reads to its closing
  // quote instead of to the first gap: typing @"docs dir completes the
  // same way a picked name does.
  if (before[at + 1] === '"') {
    const quoted = before.slice(at + 2);
    if (quoted.includes('"')) return null;
    return {start: at, end: caret, query: quoted};
  }
  const fragment = before.slice(at + 1);
  // A space ends the token: the operator moved on to writing prose.
  if (/[\s]/.test(fragment)) return null;
  return {start: at, end: caret, query: fragment};
}

function closeMentions() {
  clearTimeout(mentionState.timer);
  mentionState.timer = 0;
  mentionState.seq++;
  mentionState.items = [];
  mentionState.index = 0;
  mentionState.span = null;
  mentionState.query = '';
  mentionState.node?.remove();
  mentionState.node = null;
}

function mentionOption(item) {
  const row = element('button', null, 'mention-option');
  row.type = 'button';
  row.setAttribute('role', 'option');
  row.setAttribute('aria-selected', String(mentionState.items.indexOf(item) === mentionState.index));
  row.append(
    element('span', item.kind === 'chat' ? 'Chat' : 'File', 'mention-kind'),
    element('span', item.label, 'mention-label')
  );
  if (item.detail) row.append(element('span', item.detail, 'mention-detail'));
  // mousedown, not click: the textarea would blur and take the caret
  // with it before a click could land on the row.
  row.onmousedown = e => { e.preventDefault(); pickMention(item); };
  return row;
}

function renderMentions() {
  closeMentions();
  const token = mentionToken();
  if (!token || !view?.p || !view?.s || input.disabled) return;
  mentionState.span = token;
  mentionState.query = token.query;
  mentionState.node = element('div', null, 'mention-picker');
  mentionState.node.id = 'mentions';
  mentionState.node.setAttribute('role', 'listbox');
  mentionState.node.setAttribute('aria-label', 'Mention a file or chat');
  mentionState.node.append(element('div', 'Searching…', 'mention-empty'));
  $('composer').append(mentionState.node);
}

async function loadMentions() {
  const token = mentionToken();
  if (!token) return closeMentions();
  if (!mentionState.span || mentionState.span.start !== token.start) renderMentions();
  mentionState.span = token;
  const seq = ++mentionState.seq;
  const v = view;
  let data;
  try {
    data = await api('mentions', {project: v.p.id, key: v.s.key, session: v.s.id, q: token.query});
  } catch {
    // A picker that cannot answer says nothing rather than offering a
    // guess: the operator can still type the whole reference by hand.
    if (seq === mentionState.seq) closeMentions();
    return;
  }
  if (seq !== mentionState.seq) return;
  const items = [
    // `mention` is the spelling the grammar accepts, which for a spaced
    // path is the quoted form: the label stays readable, the insert
    // resolves.
    ...data.files.map(file => ({kind: 'file', label: '@' + file.path, insert: '@' + file.mention, detail: ''})),
    ...data.chats.map(chat => ({
      kind: 'chat',
      label: '@' + chat.key,
      insert: '@' + chat.mention,
      detail: `${Math.max(1, Math.round(chat.bytes / 1024))} KiB on disk`
    }))
  ];
  mentionState.items = items;
  mentionState.index = 0;
  const node = mentionState.node;
  if (!node) return;
  node.replaceChildren();
  if (!items.length) {
    const scope = token.query ? `No file or chat matches “${token.query}”.` : 'No file or chat to mention here.';
    node.append(element('div', scope, 'mention-empty'));
    return;
  }
  for (const group of ['file', 'chat']) {
    const rows = items.filter(item => item.kind === group);
    if (!rows.length) continue;
    node.append(element('div', group === 'file' ? 'Files' : 'Chats', 'mention-group'));
    for (const row of rows) node.append(mentionOption(row));
  }
}

function pickMention(item) {
  const span = mentionState.span;
  if (!span) return;
  input.setRangeText(item.insert + ' ', span.start, span.end, 'end');
  input.dispatchEvent(new Event('input'));
  closeMentions();
  input.focus();
}

function moveMention(step) {
  if (!mentionState.node || !mentionState.items.length) return;
  const count = mentionState.items.length;
  mentionState.index = (mentionState.index + step + count) % count;
  const rows = [...mentionState.node.querySelectorAll('.mention-option')];
  rows.forEach((row, index) => row.setAttribute('aria-selected', String(index === mentionState.index)));
  rows[mentionState.index]?.scrollIntoView({block: 'nearest'});
}

input.onkeydown = e => {
  if (mentionState.node) {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      moveMention(e.key === 'ArrowDown' ? 1 : -1);
      return;
    }
    if ((e.key === 'Enter' || e.key === 'Tab') && !e.isComposing && mentionState.items.length) {
      e.preventDefault();
      pickMention(mentionState.items[mentionState.index]);
      return;
    }
    if (e.key === 'Escape') {
      e.preventDefault();
      closeMentions();
      return;
    }
  }
  if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
    e.preventDefault();
    if (!isRunning(view) && !$('send').disabled) $('composer').requestSubmit();
  }
};

for (const [name, prompt] of [
  ['Explore project', 'Explain the structure of this project and where to start.'],
  ['Review changes', 'Review my current changes for bugs and missing tests.'],
  ['Find a bug', 'Help me diagnose this issue:\n'],
  ['Summarize architecture', 'Summarize the key architecture, modules, and data flow here.']
]) {
  const shortcut = button(name, () => insert(prompt));
  const icon = {
    'Explore project':'M2 5H8L10 7H18V16H2ZM2 9H18',
    'Review changes':'M6 4V16M3 7L6 4L9 7M14 16V4M11 13L14 16L17 13',
    'Find a bug':'M13 8A5 5 0 1 1 3 8A5 5 0 1 1 13 8M12 12L17 17',
    'Summarize architecture':'M7 2H13V7H7ZM10 7V10M4 13V10H16V13M2 13H6V17H2ZM14 13H18V17H14Z'
  }[name];
  shortcut.prepend(svgEl('0 0 20 20', 17, 17, [{d:icon, fill:'none', stroke:'currentColor','stroke-width':1.45}]));
  $('suggestions').append(shortcut);
}

$('composer').addEventListener('click', e => {
  if (e.target.matches('#composer, .composer-bar')) input.focus();
});

$('composer').onsubmit = async e => {
  e.preventDefault();
  if ($('send').disabled) return;
  closeMentions();
  const v = view, text = input.value, stop = isRunning(v);
  v.flash = '';
  const query = {project: v.p.id, key: v.s.key, session: v.s.id};
  const pendingModel = (!stop && v.s.key === 'new' && !workspace.demo) ? getPendingModel(v.p) : null;
  if (pendingModel) {
    query.provider = pendingModel.provider;
    query.model = pendingModel.model;
  }
  const pendingPolicy = (!stop && v.s.key === 'new') ? getPendingPolicy(v.p) : null;
  if (pendingPolicy) {
    query.policy = pendingPolicy;
  }
  clearTimeout(v.timer); v.epoch++;
  sending = true; controls(); notice(stop ? 'Stopping…' : 'Sending…');
  let error;
  try {
    if (stop) {
      v.run = await api('stop', {...query, run: v.run.run}, '');
    } else {
      v.autoScroll = true;
      const result = await api('prompt', query, text);
      sessionStorage.setItem(keyFor('last', v.p.id, result.key), text);
      if (sessionStorage.getItem(draft(v)) === text) sessionStorage.removeItem(draft(v));
      if (pendingModel) setPendingModel(v.p, null);
      if (view === v) {
        input.value = '';
        if (v.s.key === 'new') {
          select(v.p, result.key, 'replaceState');
          if (pendingPolicy && view) {
            view.s.approval = pendingPolicy;
            updateSettingsPolicy(view);
          }
          if (pendingModel && view) {
            view.s.provider = pendingModel.provider;
            view.s.model = pendingModel.model;
            renderModelUI();
          }
        } else {
          v.run = {run: result.run, state: 'running', pending_approval: null};
          scrollToBottom(v);
        }
      }
    }
  } catch (err) {
    error = err;
  } finally {
    sending = false; controls();
    if (v !== view && view.ready) showState(view);
    if (v === view) {
      if (error) {
        // A refused reference is the whole message: the prompt was never
        // sent, so there is no activity to check and nothing to resend
        // until the mention itself changes.
        const said = error.status === 422 ? error.message : error.message + ' Check activity before resending.';
        notice(said, () => { input.focus(); follow(v); });
        if (v.s.key !== 'new') schedule(v, 4000);
      } else {
        follow(v);
      }
    }
    if (!mobile.matches && !dialog.open) input.focus();
  }
};

let generation = 0;
async function load(route, method = 'replaceState') {
  const id = ++generation;
  try {
    const data = await api('workspace');
    if (id !== generation) return;
    const project = data.projects.find(p => p.id === route?.project) || data.projects[0];
    if (!project) throw new Error('Workspace has no available projects');
    workspace = data;
    theme(activeProfile()?.theme || 'eclipse');
    select(project, route?.project === project.id ? route.session : undefined, method);
  } catch (err) {
    if (id !== generation) return;
    dialog.close();
    $('subtitle').textContent = 'Workspace unavailable';
    notice(err.message, () => load(route, method));
  }
}

window.onpopstate = e => load(e.state);
navigation(!mobile.matches);
load(history.state);
