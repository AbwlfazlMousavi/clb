'use strict';

// The page for clb. It asks the local server what the sessions are doing and sends it what the
// person does here. Everything that comes from a session is put on the page as plain text.

(function () {
  const $ = (id) => document.getElementById(id);
  const make = (tag, className, text) => {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined && text !== null) node.textContent = text;
    return node;
  };

  // ---- the key -----------------------------------------------------------------------------------
  // It arrives in the part of the link after "#", which a browser never sends anywhere. It is kept
  // for this tab only and removed from the address bar.
  let key = '';
  const fromLink = new URLSearchParams(location.hash.slice(1)).get('k');
  if (fromLink) {
    key = fromLink;
    try { sessionStorage.setItem('clb-key', key); } catch (e) { /* private mode: keep it in memory */ }
    history.replaceState(null, '', location.pathname);
  } else {
    try { key = sessionStorage.getItem('clb-key') || ''; } catch (e) { key = ''; }
  }

  const view = {
    data: null,          // the last answer of "state"
    selected: '',        // the id of the session shown in the panel
    tab: 'screen',
    screen: null,        // the last answer of "screen" for the selected session
    held: null,          // text that was refused because a dialog was open
    stopped: false,      // the key was refused: stop asking
    choices: '',         // the dialog choices that are drawn now (to draw them only when they change)
    query: '',           // what is typed in the search box
    workspace: '',       // the workspace that is shown (its key); '' is all of them
    picked: {},          // the session last used in each workspace
    hints: [],           // what Claude suggests for the word being typed
    hintsMore: false,    // the list was already read further down
    snippetsDrawn: '',   // the snippets that are drawn now (to draw them only when they change)
    grown: 0,            // earlier lines were just asked for (up to this many), to keep the place in the screen
    again: false,        // look at the screen once more when the look that is under way is done
    answered: null,      // the question that was just answered in own words: { bind, until }
    hint: -1,            // which suggestion is marked (-1: none)
    history: 0,          // how many earlier lines the screen shows
    follow: true,        // keep the bottom of the screen in view
    logins: {},          // account name -> logged in? (from the last check)
    blocks: new Map(),   // mark in the message box ("[Image #1]", …) -> what it stands for
    boxFor: '',          // the session whose draft is in the message box now
    blocksBy: {},        // session id -> its own blocks (view.blocks is the shown session's)
    dragging: false,     // a card is being dragged: the list is not drawn again meanwhile
    orderWanted: null,   // the order just dragged into, until the server's list says the same
    orderWantedAt: 0,
  };
  try { view.selected = sessionStorage.getItem('clb-selected') || ''; } catch (e) { /* ignore */ }
  try { view.workspace = sessionStorage.getItem('clb-workspace') || ''; } catch (e) { /* ignore */ }

  async function api(name, body) {
    const response = await fetch('/api/' + name, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'X-Clb-Key': key },
      body: JSON.stringify(body || {}),
    });
    let data = {};
    try { data = await response.json(); } catch (e) { /* not JSON */ }
    if (!response.ok) {
      const error = new Error(data.error || ('The server answered ' + response.status));
      error.status = response.status;
      error.data = data;
      throw error;
    }
    return data;
  }

  // ---- small pieces ------------------------------------------------------------------------------
  let toastTimer = 0;
  function toast(text, bad) {
    const node = $('toast');
    node.textContent = text;
    node.classList.toggle('bad', !!bad);
    node.hidden = false;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => { node.hidden = true; }, bad ? 6000 : 2600);
  }

  // "Label: value" with the value in bold, built from text only.
  // An SVG element. Shapes are drawn with attributes only: the page sets no inline styles.
  function shape(tag, attrs) {
    const node = document.createElementNS('http://www.w3.org/2000/svg', tag);
    for (const [name, value] of Object.entries(attrs || {})) node.setAttribute(name, String(value));
    return node;
  }

  // The states, in the order they are drawn, with the word for each.
  const STATES = [['busy', 'working'], ['shell', 'waiting for a shell'], ['waiting', 'asking you'], ['attention', 'not started'], ['idle', 'idle'], ['error', 'stopped with an error'], ['starting', 'starting']];
  const SHORT = { idle: 'idle', busy: 'working', shell: 'shell', waiting: 'asks', attention: 'look', error: 'error', starting: 'starting', ended: 'closed' };

  // One dot per session, coloured by its state: a small picture of a group of sessions.
  function dots(sessions) {
    const row = make('span', 'dots');
    const order = STATES.map(([kind]) => kind);
    const sorted = [...sessions].sort((a, b) => order.indexOf(a.kind) - order.indexOf(b.kind));
    for (const s of sorted.slice(0, 16)) row.append(make('i', 'dot ' + s.kind));
    return row;
  }

  // A model's name as people say it: `claude-fable-5-2` is "fable 5.2".
  function modelName(id) {
    const found = /^(?:claude-)?([a-z]+)-(\d+)-(\d+)(.*)$/.exec(id);
    return found ? found[1] + ' ' + found[2] + '.' + found[3] + found[4] : id.replace(/^claude-/, '');
  }

  function labelled(node, label, value) {
    node.replaceChildren(label, make('b', '', value));
  }

  function gate(why) {
    view.stopped = true;
    $('gate-why').textContent = why || '';
    $('gate').hidden = false;
    document.body.classList.add('gated');
  }

  function failed(error) {
    if (error && error.status === 401) {
      gate('The link this tab was opened with no longer works (the page was restarted).');
    } else if (error && error.status) {
      toast(error.message, true);
    } else {
      setConnected(false);
    }
  }

  function setConnected(ok) {
    const node = $('conn');
    node.className = 'conn ' + (ok ? 'ok' : 'down');
    node.textContent = ok ? 'connected to clb on this Mac' : 'not connected; is `clb gui` still running?';
  }

  function confirmBox(text, yesLabel) {
    return new Promise((resolve) => {
      const dialog = $('dlg-confirm');
      $('confirm-text').textContent = text;
      $('confirm-yes').textContent = yesLabel;
      const done = (answer) => {
        $('confirm-yes').onclick = null;
        $('confirm-no').onclick = null;
        dialog.onclose = null;
        if (dialog.open) dialog.close();
        resolve(answer);
      };
      $('confirm-yes').onclick = () => done(true);
      $('confirm-no').onclick = () => done(false);
      dialog.onclose = () => done(false);
      dialog.showModal();
    });
  }

  const current = () => (view.data ? view.data.sessions.find((s) => s.id === view.selected) : null) || null;

  // ---- accounts ----------------------------------------------------------------------------------
  // A usage limit as a ring: how much of it is used, with the number in the middle.
  function ring(label, window, title) {
    const box = make('div', 'ring');
    const svg = shape('svg', { viewBox: '0 0 36 36', 'aria-hidden': 'true' });
    svg.append(shape('circle', { class: 'ring-track', cx: 18, cy: 18, r: 15.915 }));
    if (window) {
      const pct = Math.max(0, Math.min(100, window.pct));
      const level = pct >= 90 ? 'high' : pct >= 70 ? 'mid' : 'ok';
      // The circle is 100 long, so the dash is the percentage.
      svg.append(shape('circle', { class: 'ring-value ' + level, cx: 18, cy: 18, r: 15.915, 'stroke-dasharray': pct.toFixed(1) + ' 100', transform: 'rotate(-90 18 18)' }));
      const number = shape('text', { class: 'ring-number', x: 18, y: 22, 'text-anchor': 'middle' });
      number.textContent = String(Math.round(pct));
      svg.append(number);
      box.title = title || label + ': ' + Math.round(pct) + '% used · resets in ' + window.resets_in
        + (window.from_screen ? ' · from Claude\'s /usage, read ' + window.read_ago + ' ago' : '');
    } else {
      box.title = label + ': nothing reported yet';
      box.classList.add('empty');
    }
    // Under the ring: which limit, and in how long it starts afresh ("5h 3h 5m").
    const caption = make('span', 'ring-label', label);
    if (window && window.resets_in) caption.append(make('b', 'ring-when', window.resets_in));
    box.append(svg, caption);
    return box;
  }

  // The top line: every running session as a bar of states, and a count per state.
  function renderHello() {
    const open = view.data.sessions.filter((s) => s.kind !== 'ended');
    const line = $('hello');
    line.replaceChildren();
    if (!open.length) { line.setAttribute('aria-label', 'No session is running'); return; }
    const counts = STATES.map(([kind, word]) => [kind, word, open.filter((s) => s.kind === kind).length]).filter(([, , n]) => n > 0);
    const bar = shape('svg', { class: 'mix', viewBox: '0 0 100 8', preserveAspectRatio: 'none', 'aria-hidden': 'true' });
    let x = 0;
    for (const [kind, , n] of counts) {
      const width = (n / open.length) * 100;
      bar.append(shape('rect', { class: kind, x: x.toFixed(2), y: 0, width: Math.max(0, width - 0.8).toFixed(2), height: 8 }));
      x += width;
    }
    line.append(bar);
    for (const [kind, word, n] of counts) {
      const tally = make('span', 'tally ' + kind, String(n));
      tally.title = n + ' ' + word;
      line.append(tally);
    }
    line.setAttribute('aria-label', open.length + ' sessions open: ' + counts.map(([, word, n]) => n + ' ' + word).join(', '));
  }

  // Each folder (workspace) has a colour of its own: the line on its sessions' cards, the folder's
  // name on them, and its entry in the switch above the list.
  const spaceOf = (key) => (view.data.workspaces || []).find((w) => w.key === key);
  // A folder's colour by its place among the folders, so that making a group changes none of
  // them; the groups take the colours after the folders'.
  const spaceColour = (key) => {
    const all = view.data.workspaces || [];
    const folders = all.filter((w) => !w.group);
    const groups = all.filter((w) => w.group);
    const at = folders.findIndex((w) => w.key === key);
    const n = at >= 0 ? at : folders.length + Math.max(0, groups.findIndex((w) => w.key === key));
    return 'ws-' + (n % 8);
  };

  // Each account has a colour of its own; a session's account tag carries the same one.
  const accountColour = (name) => 'acc-' + (Math.max(0, view.data.accounts.findIndex((a) => a.name === name)) % 8);

  // The accounts clb shows (the config's, without the hidden ones), in the config's order.
  const shownAccounts = () => (view.data ? view.data.accounts : []).filter((a) => !a.hidden);

  function renderAccounts() {
    const box = $('accounts');
    box.replaceChildren();
    if (!shownAccounts().length) {
      box.append(make('span', 'hint none', 'No account is shown. All accounts lists every one on this Mac.'));
    }
    // Shown in the order of the config file, always.
    for (const account of shownAccounts()) {
      const card = make('div', 'account');
      const head = make('div', 'account-head');
      const name = make('span', 'account-name', account.name);
      name.prepend(make('i', 'dot ' + accountColour(account.name)));
      head.append(name);
      if (account.sessions) {
        const running = make('span', 'tally busy', String(account.sessions));
        running.title = account.sessions + (account.sessions === 1 ? ' session runs' : ' sessions run') + ' under this account';
        head.append(running);
      }
      if (view.logins[account.name] === false) {
        // No rings: there is nothing to use until it is logged in again.
        card.classList.add('signed-out');
        const login = make('button', 'small', 'Log in');
        login.type = 'button';
        login.title = 'Login for this account, in a Terminal window and your browser';
        login.addEventListener('click', () => loginAccount(account.name, login));
        card.append(head, make('span', 'badge', 'not logged in'), login);
        card.title = 'Log in, then press Check (or hide it under All accounts)';
      } else if (account.provider === 'codex') {
        card.append(head, make('span', 'hint', account.auto_approve ? 'Codex · Auto-approve on' : 'Codex · use /status for usage'));
      } else {
        const rings = make('div', 'rings');
        if (account.api && !account.five_hour && !account.seven_day) {
          // An account that pays per use has no limits: what it spent, and what is left of its
          // credit (counted down from what the Console showed when it was said).
          renderSpent(rings, account);
          card.append(head, rings);
          card.title = 'Pays per use: Claude reports what each turn of its sessions cost';
          box.append(card);
          continue;
        }
        rings.append(ring('5h', account.five_hour), ring('7d', account.seven_day));
        // The Fable models' own weekly limit. Claude shows it only on its /usage screen, so it is
        // there once it was read from that screen (the small button), with how long ago.
        if (account.fable) {
            rings.append(ring('Fable', { pct: account.fable.pct, resets_in: account.fable.resets_in }, account.fable.label + ': ' + Math.round(account.fable.pct) + '% used · ' + account.fable.resets + ' · read ' + account.fable.read_ago + ' ago from Claude\'s /usage screen'));
        }
        if (account.sessions) {
          const read = make('button', 'small read-usage', 'Read usage');
          read.type = 'button';
          read.title = 'Read Claude\'s /usage screen: the 5-hour, weekly and Fable limits (it is opened for a moment in a session of this account that waits for a prompt)';
          read.addEventListener('click', () => readUsage(account.name, read));
          rings.append(read);
        }
        card.append(head, rings);
        card.title = account.seen_ago ? 'Reported ' + account.seen_ago + ' ago by this account\'s own sessions' : 'No usage reported yet';
      }
      box.append(card);
    }
  }

  function money(usd) {
    return '$' + (Math.abs(usd) >= 100 ? Math.round(usd) : usd.toFixed(2));
  }

  // An API account's card: a ring of the credit used (when it was said), what was spent, and the
  // buttons to count again (⟳) and to say what the Console shows left ($).
  function renderSpent(rings, account) {
    const spent = account.spent || { total: 0, sessions: 0 };
    if (spent.credit != null) {
      const start = spent.credit;
      const used = start > 0 ? (spent.since_credit / start) * 100 : 100;
      rings.append(ring('left', { pct: used, resets_in: money(Math.max(0, spent.left)) },
        money(spent.left) + ' of ' + money(start) + ' left · ' + money(spent.since_credit) + ' spent since the Console showed ' + money(start) + ', ' + spent.credit_ago + ' ago'));
    } else {
      const unknown = ring('left', null);
      unknown.title = 'The credit left is not known: press $ and say what the Console shows';
      rings.append(unknown);
    }
    const total = make('div', 'spent');
    total.append(make('b', 'spent-usd', money(spent.total)), make('span', 'ring-label', 'spent'));
    total.title = money(spent.total) + ' spent in ' + spent.sessions + (spent.sessions === 1 ? ' session' : ' sessions') + ' of clb, as Claude reported it after each turn';
    rings.append(total);
    const read = make('button', 'small read-usage', 'Read usage');
    read.type = 'button';
    read.title = 'Count again what this account spent, and what is left of its credit';
    read.addEventListener('click', () => readUsage(account.name, read));
    const credit = make('button', 'small set-credit', 'Credit');
    credit.type = 'button';
    credit.title = 'Say what the Console shows left of this account\'s credit';
    credit.addEventListener('click', () => openCredit(account));
    rings.append(read, credit);
  }

  let creditFor = '';
  function openCredit(account) {
    creditFor = account.name;
    const spent = account.spent || {};
    $('credit-title').textContent = 'Credit of ' + account.name;
    $('credit-usd').value = spent.left != null ? Math.max(0, spent.left).toFixed(2) : '';
    $('credit-off').hidden = spent.credit == null;
    $('credit-error').hidden = true;
    $('dlg-credit').showModal();
    $('credit-usd').focus();
    $('credit-usd').select();
  }

  async function saveCredit(event, off) {
    if (event) event.preventDefault();
    const usd = off ? 'off' : $('credit-usd').value.trim();
    const error = $('credit-error');
    error.hidden = true;
    if (!usd) { error.textContent = 'Say how many dollars the Console shows left, for example 87.50.'; error.hidden = false; return; }
    $('credit-save').disabled = true;
    try {
      const data = await api('account-credit', { account: creditFor, usd });
      toast(data.spent.left != null ? creditFor + ': ' + money(data.spent.left) + ' left; clb counts down from it' : 'clb no longer counts down a credit for ' + creditFor);
      $('dlg-credit').close();
      await freshState();
    } catch (problem) {
      error.textContent = problem.message;
      error.hidden = false;
    } finally {
      $('credit-save').disabled = false;
    }
  }

  // ---- snippets: text saved once under a name, put into the prompt with a click ---------------------
  function renderSnippets() {
    const list = view.data.snippets || [];
    const drawn = JSON.stringify(list);
    if (drawn === view.snippetsDrawn) return;
    view.snippetsDrawn = drawn;
    const box = $('snippets');
    box.replaceChildren();
    for (const snippet of list) {
      const chip = make('button', 'snippet' + (snippet.secret ? ' secret' : ''), snippet.name);
      chip.type = 'button';
      chip.title = snippet.secret ? 'A secret: put into your text where the caret is' : snippet.preview;
      // (mousedown would take the caret out of the text box; the click is enough.)
      chip.addEventListener('mousedown', (event) => event.preventDefault());
      chip.addEventListener('click', () => insertSnippet(snippet.name));
      box.append(chip);
    }
    const add = make('button', 'snippet add', '+');
    add.type = 'button';
    add.id = 'btn-snippets';
    add.title = 'Snippets: add, change or remove saved text';
    add.addEventListener('click', openSnippets);
    box.append(add);
    if ($('dlg-snippets').open) renderSnippetList();
  }

  // Into the prompt, where the caret is (in place of what is selected).
  async function insertSnippet(name) {
    try {
      const data = await api('snippet-get', { name });
      const box = $('text');
      const [start, end] = [box.selectionStart, box.selectionEnd];
      box.focus();
      box.setRangeText(data.text, start, end, 'end');
      box.dispatchEvent(new Event('input', { bubbles: true }));
    } catch (error) {
      failed(error);
    }
  }

  function renderSnippetList() {
    const box = $('snippet-list');
    box.replaceChildren();
    for (const snippet of view.data.snippets || []) {
      const row = make('li');
      const name = make('span', 'name' + (snippet.secret ? ' secret' : ''), snippet.name);
      const edit = make('button', 'small', 'Change');
      edit.type = 'button';
      edit.addEventListener('click', async () => {
        try {
          const data = await api('snippet-get', { name: snippet.name });
          $('snippet-name').value = data.name;
          $('snippet-text').value = data.text;
          $('snippet-secret').checked = data.secret;
          $('snippet-text').classList.toggle('masked', data.secret);
          $('snippet-text').focus();
        } catch (error) { failed(error); }
      });
      const remove = make('button', 'small danger', 'Remove');
      remove.type = 'button';
      remove.addEventListener('click', async () => {
        try { await api('snippet-rm', { name: snippet.name }); await freshState(); renderSnippetList(); } catch (error) { failed(error); }
      });
      row.append(name, make('span', 'preview', snippet.preview), edit, remove);
      box.append(row);
    }
  }

  function openSnippets() {
    for (const id of ['snippet-name', 'snippet-text']) $(id).value = '';
    $('snippet-secret').checked = false;
    $('snippet-text').classList.remove('masked');
    $('snippet-error').hidden = true;
    renderSnippetList();
    $('dlg-snippets').showModal();
  }

  async function saveSnippet(event) {
    event.preventDefault();
    const error = $('snippet-error');
    error.hidden = true;
    try {
      await api('snippet-save', { name: $('snippet-name').value, text: $('snippet-text').value, secret: $('snippet-secret').checked });
      for (const id of ['snippet-name', 'snippet-text']) $(id).value = '';
      $('snippet-secret').checked = false;
      $('snippet-text').classList.remove('masked');
      await freshState();
      renderSnippetList();
    } catch (problem) {
      error.textContent = problem.message;
      error.hidden = false;
    }
  }

  // Claude's own /usage screen, opened for a moment in a session of the account, and read.
  async function readUsage(account, button) {
    button.disabled = true;
    try {
      const data = await api('usage-read', { account });
      if (data.spent) {
        // An account that pays per use: what it spent, and what is left.
        const spent = data.spent;
        toast(account + ': ' + money(spent.total) + ' spent' + (spent.left != null ? ' · ' + money(spent.left) + ' of ' + money(spent.credit) + ' left' : ' · press $ to say what the Console shows left'));
        refreshState();
        return;
      }
      // Every limit the screen showed: the 5-hour one, the week, the Fable week.
      const named = (part) => data.bars.find((bar) => bar.label.toLowerCase().includes(part));
      const said = [['session', '5h'], ['all models', 'week'], ['fable', 'Fable week']]
        .map(([part, word]) => [named(part), word]).filter(([bar]) => bar)
        .map(([bar, word]) => word + ' ' + Math.round(bar.pct) + '%');
      toast(said.length ? 'From /usage: ' + said.join(' · ') : 'Claude\'s /usage showed no limits for this account');
      refreshState();
    } catch (error) {
      failed(error);
    } finally {
      button.disabled = false;
    }
  }

  // ---- how busy the machines are: three small bars each (CPU, memory, GPU) ------------------------
  function renderMachines() {
    const box = $('machines');
    box.replaceChildren();
    for (const m of view.data.hardware || []) {
      // A reading every few seconds; one much older than that is not how the machine is now.
      const stale = m.reachable && m.age > 30;
      const chip = make('span', 'machine' + (m.reachable && !stale ? '' : ' off'));
      chip.append(make('b', '', m.name));
      const svg = shape('svg', { viewBox: '0 0 36 24', 'aria-hidden': 'true' });
      const values = [['C', m.cpu], ['R', m.ram], ['G', m.gpu]];
      values.forEach(([key, value], i) => {
        const x = i * 13;
        svg.append(shape('rect', { class: 'bar-track', x, y: 0, width: 10, height: 16, rx: 2.5 }));
        if (m.reachable && value !== null && value !== undefined) {
          const height = Math.max(1.5, (Math.min(100, value) / 100) * 16);
          const level = value >= 90 ? 'high' : value >= 70 ? 'mid' : 'ok';
          svg.append(shape('rect', { class: 'bar-fill ' + level, x, y: (16 - height).toFixed(2), width: 10, height: height.toFixed(2), rx: 2.5 }));
        }
        const letter = shape('text', { class: 'bar-key', x: x + 5, y: 23.5, 'text-anchor': 'middle' });
        letter.textContent = key;
        svg.append(letter);
      });
      chip.append(svg);
      const gpu = m.gpu === null || m.gpu === undefined ? 'GPU –' : 'GPU ' + Math.round(m.gpu) + '%' + (m.vram_total ? ' (' + (m.vram_used / 1024).toFixed(1) + ' of ' + Math.round(m.vram_total / 1024) + ' GB)' : '');
      chip.title = m.reachable
        ? m.name + ' · CPU ' + m.cpu + '% (load ' + m.load + ' of ' + m.threads + ') · RAM ' + m.ram + '% (' + m.ram_free_gb + ' of ' + m.ram_total_gb + ' GB free) · ' + gpu + (m.note ? ' · ' + m.note : '')
        : m.name + ' cannot be reached';
      if (stale) chip.title += ' · this reading is ' + m.age + ' s old: ' + m.name + ' does not answer now';
      if (m.note) chip.classList.add('noted');
      box.append(chip);
    }
  }

  // ---- the list ----------------------------------------------------------------------------------
  function sessionButton(s) {
    const button = make('button', 'session ' + spaceColour(s.workspace));
    button.type = 'button';
    if (s.id === view.selected) button.setAttribute('aria-current', 'true');
    const top = make('div', 'session-top');
    const state = make('span', 'chip ' + s.kind, SHORT[s.kind] || s.status);
    state.title = s.status;
    top.append(make('span', 'session-id', s.id), make('span', 'session-name', s.name), make('span', 'grow'), state);
    // Under the name: the account (in its colour), the model, and how long ago it last did something.
    // (The folder is the workspace; it is shown once, above the list and in the panel.)
    const meta = make('div', 'session-meta');
    const account = make('span', 'tag', s.account);
    account.prepend(make('span', 'dot ' + accountColour(s.account)));
    meta.append(account);
    if (s.headless) {
      const headless = make('span', 'tag', 'headless');
      headless.title = 'Claude runs headless (claude -p) in this session: its screen shows the turns, the tools and what they cost';
      meta.append(headless);
    }
    if (s.model) {
      const model = make('span', 'tag model', modelName(s.model));
      model.title = s.model;
      meta.append(model);
    }
    // Its workspace, by name, in its colour: its folder, or the group it was put in. With one
    // folder chosen every card is in it, so the line on the card says it all; in a group the
    // cards come from different folders, so each names its own.
    const space = spaceOf(s.workspace);
    const chosen = spaceOf(view.workspace);
    if (space && !view.workspace) {
      const where = make('span', 'tag space', space.name);
      where.title = space.group ? 'In the group ' + space.name + ' · ' + s.cwd : space.path;
      meta.append(where);
    } else if (chosen && chosen.group) {
      const folder = make('span', 'tag', s.folder);
      folder.title = s.cwd;
      meta.append(folder);
    }
    meta.append(make('span', 'grow'), make('span', 'age', (s.kind === 'ended' ? 'closed ' : '') + s.age + ' ago'));
    button.append(top, meta);
    button.title = s.status + ' · ' + s.account + (s.model ? ' · ' + s.model : '') + ' · ' + s.cwd;
    if (s.result) button.append(make('div', 'session-result', s.result));
    button.addEventListener('click', () => {
      select(s.id);
      // (With the keyboard going to the screen, the card does not keep the focus.)
      if (keyboardOn() && s.kind !== 'ended') button.blur();
    });
    const item = make('li');
    item.dataset.id = s.id;
    item.append(button);
    if (s.kind !== 'ended') {
      // Dragged to another place, or onto a group (see "your own order and your own groups").
      button.addEventListener('pointerdown', (event) => dragStart(event, s, item));
      button.addEventListener('keydown', (event) => moveByKey(event, s.id));
    }
    return item;
  }

  // A closed session: the same row, with Resume and Forget right under it.
  function closedItem(s) {
    const item = sessionButton(s);
    // Its Resume and Forget only once it is chosen (a click on it shows them).
    if (s.id !== view.selected) return item;
    const actions = make('div', 'closed-actions');
    if (s.resumable) {
      const resume = make('button', 'small primary', 'Resume');
      resume.type = 'button';
      resume.title = 'Open ' + s.id + ' again with the same conversation';
      resume.addEventListener('click', () => resumeById(s.id, resume));
      actions.append(resume);
    }
    const forget = make('button', 'small', 'Forget');
    forget.type = 'button';
    forget.title = 'Remove ' + s.id + ' from this list';
    forget.addEventListener('click', () => forgetById(s.id));
    actions.append(forget);
    item.append(actions);
    return item;
  }

  // ---- workspaces: the sessions of one folder ----------------------------------------------------
  const inWorkspace = (s) => !view.workspace || s.workspace === view.workspace;

  function renderWorkspaces() {
    if (view.dragging) return;
    const all = view.data.workspaces || [];
    // A workspace whose last session is gone is no longer chosen.
    if (view.workspace && !all.some((w) => w.key === view.workspace)) view.workspace = '';
    // The user's groups are shown also when empty (they are first in the list); a folder while a
    // session runs in it.
    const shown = all.filter((w) => w.group || w.open > 0 || w.key === view.workspace);
    const box = $('workspaces');
    box.hidden = shown.length === 0;
    box.replaceChildren();
    const entry = (key, name, count, title, mine) => {
      const button = make('button', 'workspace' + (key ? ' ' + spaceColour(key) : '') + (mine ? ' group' : ''), name);
      button.type = 'button';
      button.setAttribute('role', 'tab');
      button.setAttribute('aria-selected', String(view.workspace === key));
      button.dataset.key = key;
      button.title = title;
      button.append(make('span', 'count', String(count)));
      // A dot per running session, coloured by its state.
      button.append(dots(view.data.sessions.filter((s) => s.kind !== 'ended' && (!key || s.workspace === key))));
      button.addEventListener('click', () => setWorkspace(key));
      if (!key) return button;
      if (mine) {
        // Its ✎: rename it, or remove it.
        const edit = make('button', 'ws-edit', '✎');
        edit.type = 'button';
        edit.title = 'Rename or remove the group ' + name;
        edit.setAttribute('aria-label', 'Rename or remove the group ' + name);
        edit.addEventListener('click', () => openGroup(key, ''));
        const holder = make('span', 'ws-entry');
        holder.append(button, edit);
        return holder;
      }
      // Its own +: a new session in this folder (only an account and a name are asked).
      const add = make('button', 'ws-add', '+');
      add.type = 'button';
      add.title = 'New session in ' + name;
      add.setAttribute('aria-label', 'New session in ' + name);
      add.addEventListener('click', () => openNew(key));
      const group = make('span', 'ws-entry');
      group.append(button, add);
      return group;
    };
    box.append(entry('', 'All', all.reduce((sum, w) => sum + w.open, 0), 'Every session'));
    for (const w of shown) box.append(entry(w.key, w.name, w.open, w.group ? 'Your group ' + w.name + ': drag sessions onto it' : w.path, w.group));
    const add = make('button', 'ws-new', '+ Group');
    add.type = 'button';
    add.title = 'New group: a workspace of your own. Drag sessions onto it, from any folder.';
    add.addEventListener('click', () => openGroup(null, ''));
    box.append(add);
  }

  // Shift to another workspace: its sessions only, and back on the session last used there.
  function setWorkspace(key) {
    view.picked[view.workspace] = view.selected;
    view.workspace = key;
    try { sessionStorage.setItem('clb-workspace', key); } catch (e) { /* ignore */ }
    const mine = view.data.sessions.filter(inWorkspace);
    if (!mine.some((s) => s.id === view.selected)) {
      const back = mine.find((s) => s.id === view.picked[key]) || mine.find((s) => s.kind !== 'ended') || mine[0];
      select(back ? back.id : '');
    }
    renderWorkspaces();
    renderSessions();
    renderPanel();
  }

  // ---- your own order and your own groups: drag a card ------------------------------------------
  // A running session's card is dragged with the mouse (on a touch screen: held a moment, then
  // dragged): up or down the list to give it another place, or onto a group in the workspaces to
  // put it into that group (onto its own folder: out of the group again). Esc while dragging puts
  // it back. Alt+↑ and Alt+↓ on a card move it one place.
  const drag = { id: '', item: null, ghost: null, pointer: null, touch: false, on: false, x: 0, y: 0, dx: 0, dy: 0, timer: 0, target: '', start: '' };
  let swallowClick = 0;

  const isGroup = (key) => { const space = key ? spaceOf(key) : null; return !!(space && space.group); };
  const listIds = () => [...$('sessions').children].map((li) => li.dataset.id).filter(Boolean);

  // The running sessions in the order they are shown: the server's, or the one just dragged into.
  function orderedRunning() {
    const running = view.data.sessions.filter((s) => s.kind !== 'ended');
    const wanted = view.orderWanted;
    if (!wanted) return running;
    const at = (s) => { const i = wanted.indexOf(s.id); return i < 0 ? Infinity : i; };
    return [...running].sort((a, b) => at(a) - at(b));
  }

  // The server's list has the order that was dragged into (or it is long ago): it is the one again.
  function orderSettled() {
    if (!view.orderWanted) return;
    const now = view.data.sessions.filter((s) => s.kind !== 'ended').map((s) => s.id);
    const wanted = view.orderWanted.filter((id) => now.includes(id));
    if (now.filter((id) => wanted.includes(id)).join(' ') === wanted.join(' ') || Date.now() - view.orderWantedAt > 10000) view.orderWanted = null;
  }

  // The cards in this order. Maybe only some of the running sessions are shown (one workspace, a
  // search): those change places among themselves, and the others keep theirs.
  async function saveOrder(shown) {
    const all = orderedRunning().map((s) => s.id);
    const slots = all.map((id, at) => (shown.includes(id) ? at : -1)).filter((at) => at >= 0);
    const next = [...all];
    slots.forEach((slot, n) => { next[slot] = shown[n]; });
    view.orderWanted = next;
    view.orderWantedAt = Date.now();
    renderSessions();
    try {
      await api('order-save', { ids: next });
    } catch (error) {
      view.orderWanted = null;
      failed(error);
    }
    await freshState();
  }

  function moveByKey(event, id) {
    if (!event.altKey || event.ctrlKey || event.metaKey || (event.key !== 'ArrowUp' && event.key !== 'ArrowDown')) return;
    event.preventDefault();
    event.stopPropagation();
    const ids = listIds();
    const at = ids.indexOf(id);
    const to = at + (event.key === 'ArrowUp' ? -1 : 1);
    if (at < 0 || to < 0 || to >= ids.length) return;
    [ids[at], ids[to]] = [ids[to], ids[at]];
    saveOrder(ids).then(() => {
      const again = document.querySelector('#sessions li[data-id="' + id + '"] .session');
      if (again) again.focus();
    });
  }

  function dragStart(event, s, item) {
    if (event.button !== 0 || drag.item) return;
    Object.assign(drag, { id: s.id, item, pointer: event.pointerId, touch: event.pointerType === 'touch', on: false, x: event.clientX, y: event.clientY, target: '', start: listIds().join(' ') });
    window.addEventListener('pointermove', dragMove, { passive: false });
    window.addEventListener('pointerup', dragEnd);
    window.addEventListener('pointercancel', dragCancel);
    window.addEventListener('touchmove', holdStill, { passive: false });
    window.addEventListener('keydown', dragKey, true);
    // On a touch screen a card is held a moment first, so that a quick swipe still scrolls.
    if (drag.touch) drag.timer = setTimeout(() => beginDrag(drag.x, drag.y), 380);
  }

  function holdStill(event) {
    if (drag.on) event.preventDefault();
  }

  function dragKey(event) {
    if (event.key !== 'Escape' || !drag.item) return;
    event.preventDefault();
    event.stopPropagation();
    dragCancel();
  }

  function beginDrag(x, y) {
    if (!drag.item || drag.on) return;
    // The list may have been drawn again since the card was pressed: the same card, new element.
    if (!drag.item.isConnected) drag.item = document.querySelector('#sessions li[data-id="' + drag.id + '"]');
    if (!drag.item) { dragCancel(); return; }
    drag.on = true;
    view.dragging = true;
    const rect = drag.item.getBoundingClientRect();
    drag.dx = x - rect.left;
    drag.dy = y - rect.top;
    const ghost = make('ul', 'sessions drag-ghost');
    ghost.setAttribute('aria-hidden', 'true');
    ghost.style.width = rect.width + 'px';
    ghost.append(drag.item.cloneNode(true));
    document.body.append(ghost);
    drag.ghost = ghost;
    drag.item.classList.add('dragging');
    document.body.classList.add('is-dragging');
    if (window.getSelection) window.getSelection().removeAllRanges();
    if (drag.touch && navigator.vibrate) navigator.vibrate(8);
    placeGhost(x, y);
  }

  function placeGhost(x, y) {
    if (drag.ghost) drag.ghost.style.transform = 'translate(' + (x - drag.dx) + 'px, ' + (y - drag.dy) + 'px) rotate(1deg)';
  }

  function dragMove(event) {
    if (event.pointerId !== drag.pointer) return;
    const far = Math.hypot(event.clientX - drag.x, event.clientY - drag.y);
    if (!drag.on) {
      // A finger that moves before it held still is scrolling; a mouse starts after a few pixels.
      if (drag.touch) {
        if (far > 8) dragCancel();
        return;
      }
      if (far < 6) return;
      beginDrag(drag.x, drag.y);
    }
    event.preventDefault();
    placeGhost(event.clientX, event.clientY);
    dropTarget(event.clientX, event.clientY);
  }

  // Where the card would go: onto a workspace that takes it, or a place in the list.
  function dropTarget(x, y) {
    for (const lit of document.querySelectorAll('#workspaces .drop-here')) lit.classList.remove('drop-here');
    drag.target = '';
    const under = document.elementFromPoint(x, y);
    const entry = under && under.closest('#workspaces .workspace');
    if (entry) {
      const s = view.data.sessions.find((one) => one.id === drag.id);
      const key = entry.dataset.key;
      const space = key ? spaceOf(key) : null;
      // Into a group; or, from a group, back to its own folder.
      if (s && space && key !== s.workspace && (space.group || (key === s.folder_key && isGroup(s.workspace)))) {
        entry.classList.add('drop-here');
        drag.target = key;
      }
      return;
    }
    const list = $('sessions');
    const side = list.closest('.side').getBoundingClientRect();
    if (x < side.left || x > side.right) return;
    // The card goes before the first card whose middle is below the pointer.
    let before = null;
    for (const li of list.children) {
      if (li === drag.item) continue;
      const r = li.getBoundingClientRect();
      if (y < r.top + r.height / 2) { before = li; break; }
    }
    if (before ? before !== drag.item.nextElementSibling : list.lastElementChild !== drag.item) list.insertBefore(drag.item, before);
  }

  function stopListening() {
    clearTimeout(drag.timer);
    window.removeEventListener('pointermove', dragMove);
    window.removeEventListener('pointerup', dragEnd);
    window.removeEventListener('pointercancel', dragCancel);
    window.removeEventListener('touchmove', holdStill);
    window.removeEventListener('keydown', dragKey, true);
  }

  function endDrag() {
    if (drag.ghost) drag.ghost.remove();
    if (drag.item) drag.item.classList.remove('dragging');
    document.body.classList.remove('is-dragging');
    for (const lit of document.querySelectorAll('#workspaces .drop-here')) lit.classList.remove('drop-here');
    const was = { on: drag.on, id: drag.id, target: drag.target, start: drag.start };
    Object.assign(drag, { id: '', item: null, ghost: null, pointer: null, on: false, target: '' });
    view.dragging = false;
    return was;
  }

  function dragCancel() {
    stopListening();
    if (endDrag().on) {
      swallowClick = Date.now();
      renderSessions();
      renderWorkspaces();
    }
  }

  async function dragEnd(event) {
    if (event.pointerId !== drag.pointer) return;
    stopListening();
    const order = listIds();
    const was = endDrag();
    // Not dragged: a click, and the card is chosen as always.
    if (!was.on) return;
    swallowClick = Date.now();
    if (was.target) {
      renderSessions();
      renderWorkspaces();
      await moveToSpace(was.id, was.target);
    } else if (order.join(' ') !== was.start) {
      await saveOrder(order);
    } else {
      renderSessions();
      renderWorkspaces();
    }
  }

  // Into a group of the user's own, or out of one (back to its folder's workspace).
  async function moveToSpace(id, key) {
    const space = spaceOf(key);
    if (!space) return;
    try {
      if (space.group) {
        await api('ws-group', { key, ids: [id] });
        toast(id + ' is in the group ' + space.name + ' now');
      } else {
        await api('ws-ungroup', { ids: [id] });
        toast(id + ' is back in ' + space.name);
      }
    } catch (error) { failed(error); }
    await freshState();
  }

  // The panel's "Workspace": the session's folder, or one of the groups (or a new one).
  function renderPlace(s) {
    const select = $('p-group');
    const groups = (view.data.workspaces || []).filter((w) => w.group);
    const options = [['', (s.folder || 'its folder') + ' (its folder)'], ...groups.map((g) => [g.key, g.name]), ['+', 'New group…']];
    const value = isGroup(s.workspace) ? s.workspace : '';
    const drawn = JSON.stringify([s.id, options, value]);
    if (select.dataset.drawn === drawn) return;
    select.replaceChildren(...options.map(([key, label]) => { const option = make('option', '', label); option.value = key; return option; }));
    select.value = value;
    select.dataset.drawn = drawn;
  }

  async function placeChanged() {
    const s = current();
    const select = $('p-group');
    if (!s) return;
    const key = select.value;
    if (key === '+') {
      select.dataset.drawn = '';
      renderPlace(s);
      openGroup(null, s.id);
      return;
    }
    if (key) {
      await moveToSpace(s.id, key);
      return;
    }
    try {
      await api('ws-ungroup', { ids: [s.id] });
      toast(s.id + ' is back in its folder\'s workspace');
    } catch (error) { failed(error); }
    await freshState();
  }

  // ---- groups: make one, rename it, remove it ----------------------------------------------------
  let groupEditing = '';   // the group being renamed ('' for a new one)
  let groupFor = '';       // a session that goes into the new group

  function openGroup(key, forId) {
    const space = key ? spaceOf(key) : null;
    groupEditing = space ? space.key : '';
    groupFor = forId || '';
    $('group-title').textContent = space ? 'Group ' + space.name : 'New group';
    $('group-name').value = space ? space.name : '';
    $('group-drop').hidden = !space;
    $('group-error').hidden = true;
    $('dlg-group').showModal();
    $('group-name').focus();
  }

  async function saveGroup(event) {
    event.preventDefault();
    const name = $('group-name').value.trim();
    const error = $('group-error');
    error.hidden = true;
    if (!name) { error.textContent = 'Give the group a name.'; error.hidden = false; return; }
    $('group-save').disabled = true;
    try {
      if (groupEditing) {
        await api('ws-rename', { key: groupEditing, name });
        toast('The group is called ' + name + ' now');
      } else {
        await api('ws-group', { name, ids: groupFor ? [groupFor] : [] });
        toast(groupFor ? groupFor + ' is in the new group ' + name : 'Made the group ' + name + '. Drag sessions onto it.');
      }
      $('dlg-group').close();
      await freshState();
    } catch (problem) {
      error.textContent = problem.message;
      error.hidden = false;
    } finally {
      $('group-save').disabled = false;
    }
  }

  async function dropGroup() {
    const space = spaceOf(groupEditing);
    if (!space) return;
    const n = space.open + space.closed;
    const what = n === 1
      ? ' Its session is back in its folder\'s workspace; it is not closed.'
      : n ? ' Its ' + n + ' sessions are back in their folders\' workspaces; none of them is closed.' : '';
    if (!(await confirmBox('Remove the group ' + space.name + '?' + what, 'Remove it'))) return;
    try {
      await api('ws-drop', { key: space.key });
      $('dlg-group').close();
      if (view.workspace === space.key) setWorkspace('');
      toast('Removed the group ' + space.name);
    } catch (error) { failed(error); }
    await freshState();
  }

  // ---- ↑ and ↓ in the message box: what was sent to this session before, as in a terminal --------
  // ↑ on the box's first line goes back one prompt (the newest first), ↓ on its last line forward
  // again, and past the newest to what was being written. A prompt that is changed is what is
  // being written from then on. A secret snippet, written down under its name, is put back.
  const recall = { id: '', list: null, at: -1, draft: '', shown: '', asking: false };

  function resetRecall() {
    Object.assign(recall, { id: '', list: null, at: -1, draft: '', shown: '' });
  }

  function recallKey(event) {
    if (event.shiftKey || event.altKey || event.ctrlKey || event.metaKey) return false;
    const box = $('text');
    if (box.selectionStart !== box.selectionEnd || !view.selected) return false;
    if (event.key === 'ArrowUp' && !box.value.slice(0, box.selectionStart).includes('\n')) {
      recallStep(true);
      return true;
    }
    if (event.key === 'ArrowDown' && recall.at >= 0 && recall.id === view.selected && !box.value.slice(box.selectionEnd).includes('\n')) {
      recallStep(false);
      return true;
    }
    return false;
  }

  // A secret snippet's text back in place of its name (`‹name›`).
  async function withSecrets(text) {
    let out = text;
    const names = new Set([...text.matchAll(/‹([^›\n]{1,80})›/g)].map((m) => m[1]));
    for (const name of names) {
      const known = ((view.data && view.data.snippets) || []).find((one) => one.secret && one.name.toLowerCase() === name.toLowerCase());
      if (!known) continue;
      try {
        const snippet = await api('snippet-get', { name: known.name });
        out = out.split('‹' + name + '›').join(snippet.text);
      } catch (error) { /* left as it was written down */ }
    }
    return out;
  }

  async function recallStep(older) {
    const box = $('text');
    const id = view.selected;
    if (recall.asking) return;
    if (recall.id !== id || !recall.list) {
      recall.asking = true;
      try {
        const answer = await api('history', { id });
        Object.assign(recall, { id, list: answer.prompts || [], at: -1, draft: box.value, shown: '' });
      } catch (error) {
        failed(error);
        return;
      } finally {
        recall.asking = false;
      }
      if (view.selected !== id) return;
    }
    const next = recall.at + (older ? 1 : -1);
    if (next >= recall.list.length) {
      // Nothing older: the caret goes to the start, as the key would do.
      box.setSelectionRange(0, 0);
      return;
    }
    if (recall.at < 0) recall.draft = box.value;
    recall.at = Math.max(next, -1);
    const text = recall.at < 0 ? recall.draft : await withSecrets(recall.list[recall.at]);
    if (view.selected !== id) return;
    recall.shown = text;
    box.value = text;
    box.dispatchEvent(new Event('input', { bubbles: true }));
    // Going back, a prompt of several lines shows its start, so that ↑ goes on further back; a
    // prompt of one line, and anything going forward, its end.
    const at = older && text.includes('\n') ? 0 : text.length;
    box.setSelectionRange(at, at);
  }

  // A prompt from the history that is changed is the text being written now.
  function recallEdited() {
    const box = $('text');
    if (recall.at >= 0 && box.value !== recall.shown) {
      recall.draft = box.value;
      recall.at = -1;
    }
  }

  // What is typed in the search box, against everything a card says about a session.
  function matches(s) {
    const query = view.query.trim().toLowerCase();
    if (!query) return true;
    const space = spaceOf(s.workspace);
    const text = [s.id, s.name, s.account, s.model || '', s.model ? modelName(s.model) : '', s.status, s.cwd, space ? space.name : '', s.folder || '', s.result || ''].join(' ').toLowerCase();
    return query.split(/\s+/).every((word) => text.includes(word));
  }

  function openSearch() {
    const box = $('search');
    box.hidden = false;
    $('btn-search').hidden = true;
    box.focus();
  }

  function closeSearch() {
    const box = $('search');
    box.value = '';
    view.query = '';
    box.hidden = true;
    $('btn-search').hidden = false;
    renderSessions();
  }

  function renderSessions() {
    if (view.dragging) return;
    const running = orderedRunning().filter((s) => inWorkspace(s) && matches(s));
    const ended = view.data.sessions.filter((s) => s.kind === 'ended' && inWorkspace(s) && matches(s));
    const chosen = spaceOf(view.workspace);
    $('no-sessions').textContent = view.query.trim()
      ? 'No match.'
      : chosen && chosen.group
        ? 'No sessions in ' + chosen.name + ' yet. Choose All, then drag a session onto ' + chosen.name + ', or pick the group under Workspace on a session.'
        : 'No sessions yet.';
    $('sessions').replaceChildren(...running.map(sessionButton));
    $('no-sessions').hidden = running.length > 0;
    $('ended').replaceChildren(...ended.map(closedItem));
    $('ended-box').hidden = ended.length === 0;
    $('ended-count').textContent = ended.length ? '(' + ended.length + ')' : '';
    $('btn-close-all').hidden = running.length === 0;
  }

  // ---- each session's own draft --------------------------------------------------------------------
  // What is written in the message box belongs to the session it was written for, and is kept in
  // the browser (localStorage), so that it is still there after a switch, a reload or a restart of
  // the browser, until it is sent.
  const DRAFT = 'clb-draft:';

  function keptBlock(b) {
    return { kind: b.kind, n: b.n, mark: b.mark, name: b.name, size: b.size, content: b.content, file: b.file };
  }

  function loadDraft(id) {
    try { return JSON.parse(localStorage.getItem(DRAFT + id) || 'null'); } catch (e) { return null; }
  }

  function storeDraft(id, draft) {
    try {
      if (draft && draft.text) localStorage.setItem(DRAFT + id, JSON.stringify(draft));
      else localStorage.removeItem(DRAFT + id);
    } catch (e) { /* full or private mode: kept only while the page is open */ }
  }

  function saveDraft() {
    const id = view.boxFor;
    if (!id) return;
    const text = $('text').value;
    storeDraft(id, { text, blocks: blocksIn(text).filter((b) => !b.pending).map(keptBlock) });
  }

  // A file that finished going to the Mac after its session was left: into that session's kept draft.
  function fileIntoDraft(id, old, b) {
    const draft = loadDraft(id);
    if (!draft) return;
    draft.text = draft.text.split(old).join(b.mark);
    if (!draft.text.includes(b.mark)) return;
    draft.blocks = (draft.blocks || []).filter((one) => one.mark !== b.mark).concat([keptBlock(b)]);
    storeDraft(id, draft);
  }

  // A session that goes on under a new id (resumed, moved) keeps what was written for it.
  function carryDraft(from, to) {
    const draft = loadDraft(from);
    if (draft && from !== to && !loadDraft(to)) storeDraft(to, draft);
  }

  // Puts the shown session's draft in the box, after keeping the one that was there.
  function syncDraft() {
    if (view.boxFor === view.selected) return;
    saveDraft();
    const id = view.selected;
    const draft = id ? loadDraft(id) : null;
    if (!view.blocksBy[id]) {
      view.blocksBy[id] = new Map(((draft && draft.blocks) || []).map((b) => [b.mark, Object.assign({ url: '' }, b, { pending: false })]));
    }
    view.boxFor = id;
    view.blocks = view.blocksBy[id];
    $('text').value = (draft && draft.text) || '';
    $('text').dispatchEvent(new Event('input'));
  }

  // A session that is forgotten takes its draft with it.
  function pruneDrafts() {
    if (!view.data) return;
    const known = new Set(view.data.sessions.map((s) => s.id));
    try {
      for (let i = localStorage.length - 1; i >= 0; i--) {
        const k = localStorage.key(i);
        if (k && k.startsWith(DRAFT) && !known.has(k.slice(DRAFT.length))) localStorage.removeItem(k);
      }
    } catch (e) { /* ignore */ }
  }

  function select(id) {
    if (view.selected !== id) {
      view.selected = id;
      view.screen = null;
      view.held = null;
      hideHints();
      view.history = 0;
      view.grown = 0;
      view.follow = true;
      $('history').value = '0';
      $('btn-force').hidden = true;
      $('screen').textContent = '';
      resetRecall();
      try { sessionStorage.setItem('clb-selected', id); } catch (e) { /* ignore */ }
    }
    syncDraft();
    renderSessions();
    renderPanel();
    refreshScreen();
    if (view.tab === 'result') loadResult();
  }

  // ---- the panel ---------------------------------------------------------------------------------
  function renderPanel() {
    syncDraft();
    const s = current();
    $('panel').hidden = !s;
    $('empty').hidden = !!s;
    if (!s) return;
    const ended = s.kind === 'ended';
    $('p-tag').textContent = s.id + ' · ' + s.name + ' · ' + s.account + (s.headless ? ' · headless' : '');
    $('p-status').className = 'chip ' + s.kind;
    $('p-status').textContent = s.status;
    $('p-attached').hidden = !s.attached;
    $('p-path').textContent = s.cwd;
    renderPlace(s);
    $('p-named').textContent = s.named_by === 'you' ? 'Named by you.' : s.named_by === 'claude' ? 'Named by Claude. Rename gives it a name of your own.' : 'No name yet: shown under the folder\'s name until Claude names it.';
    // An ended session can be opened again when it got as far as a Claude conversation.
    $('btn-resume').hidden = !(ended && s.resumable);
    // It can go on under another account (`clb move`).
    $('btn-move').hidden = !s.movable;
    // The model and the permission mode of a running session, and the two ways to change them.
    $('p-run').hidden = ended || !s.alive;
    labelled($('p-model'), 'Model: ', s.model || 'not known yet');
    labelled($('p-mode'), 'Mode: ', (view.screen && view.screen.id === s.id && view.screen.mode) || 'not known yet');
    $('btn-mode').disabled = s.kind === 'waiting' || s.kind === 'starting' || s.kind === 'attention';

    const banner = $('p-banner');
    banner.className = 'banner';
    if (s.kind === 'waiting') {
      banner.textContent = 'A dialog is open' + (s.pending ? ': ' + s.pending : '');
      banner.hidden = false;
    } else if (s.kind === 'attention' || s.kind === 'starting') {
      banner.textContent = 'Not started yet. If it asks something, answer below.';
      banner.hidden = s.kind === 'starting';
    } else if (s.kind === 'error') {
      banner.textContent = s.status;
      banner.classList.add('error');
      banner.hidden = false;
    } else {
      banner.hidden = true;
    }

    $('btn-stop').disabled = !(s.kind === 'busy' || s.kind === 'waiting');
    $('btn-stop').hidden = ended;
    // The real screen can be opened as long as the session is still on its screen (also after an error).
    $('btn-terminal').hidden = ended;
    $('history-box').hidden = ended || view.tab !== 'screen' || fullscreenNow();
    $('fs-scroll').hidden = ended || view.tab !== 'screen' || !fullscreenNow();
    $('btn-close').hidden = ended;
    $('btn-forget').hidden = !ended;
    $('live').hidden = ended || !s.alive;
    if (ended && view.tab === 'screen') setTab('result');
    $('tab-screen').hidden = ended;
  }

  // The selected session runs in Claude's full-screen mode (as far as the last look at it says).
  function fullscreenNow() {
    return !!(view.screen && view.screen.id === view.selected && view.screen.fullscreen);
  }

  function setTab(tab) {
    view.tab = tab;
    $('tab-screen').setAttribute('aria-selected', String(tab === 'screen'));
    $('tab-result').setAttribute('aria-selected', String(tab === 'result'));
    $('screen').hidden = tab !== 'screen';
    $('result').hidden = tab !== 'result';
    $('history-box').hidden = tab !== 'screen' || fullscreenNow();
    $('fs-scroll').hidden = tab !== 'screen' || !fullscreenNow();
    if (tab === 'result') loadResult(); else refreshScreen();
  }

  async function loadResult() {
    const id = view.selected;
    if (!id) return;
    try {
      const data = await api('result', { id });
      if (id !== view.selected) return;
      renderResult(data.text || 'No result yet.');
    } catch (error) { failed(error); }
  }

  // ---- a result, with its tables drawn as tables ---------------------------------------------------
  // Claude writes a table as Markdown: rows of "| a | b |" with a row of "|---|---|" under the first.
  function tableCells(line) {
    let text = line.trim();
    if (text.startsWith('|')) text = text.slice(1);
    if (text.endsWith('|') && !text.endsWith('\\|')) text = text.slice(0, -1);
    const cells = [''];
    for (let i = 0; i < text.length; i += 1) {
      if (text[i] === '\\' && text[i + 1] === '|') { cells[cells.length - 1] += '|'; i += 1; }
      else if (text[i] === '|') cells.push('');
      else cells[cells.length - 1] += text[i];
    }
    return cells.map((cell) => cell.trim());
  }

  function isTableRule(line) {
    return line.includes('-') && line.includes('|') && tableCells(line).every((cell) => /^:?-+:?$/.test(cell));
  }

  // A cell's text, with **bold** and `code` shown as such. Everything is inserted as text.
  function cellContent(cell, text) {
    for (const piece of text.split(/(\*\*[^*]+\*\*|`[^`]+`)/)) {
      if (piece.startsWith('**') && piece.endsWith('**') && piece.length > 4) cell.append(make('b', '', piece.slice(2, -2)));
      else if (piece.startsWith('`') && piece.endsWith('`') && piece.length > 2) cell.append(make('code', '', piece.slice(1, -1)));
      else if (piece) cell.append(document.createTextNode(piece));
    }
  }

  function renderResult(text) {
    const box = $('result');
    box.replaceChildren();
    const lines = text.split('\n');
    let plain = [];
    const flush = () => { if (plain.length) { box.append(make('div', 'result-text', plain.join('\n'))); plain = []; } };
    let fenced = false;
    for (let i = 0; i < lines.length; i += 1) {
      if (lines[i].trimStart().startsWith('```')) fenced = !fenced;
      const starts = !fenced && lines[i].includes('|') && i + 1 < lines.length && isTableRule(lines[i + 1])
        && tableCells(lines[i]).length === tableCells(lines[i + 1]).length;
      if (!starts) { plain.push(lines[i]); continue; }
      flush();
      const header = tableCells(lines[i]);
      const align = tableCells(lines[i + 1]).map((rule) => (rule.startsWith(':') && rule.endsWith(':') ? 'center' : rule.endsWith(':') ? 'right' : ''));
      const table = make('table', 'result-table');
      const head = make('tr');
      header.forEach((cell, column) => { const th = make('th'); if (align[column]) th.setAttribute('align', align[column]); cellContent(th, cell); head.append(th); });
      table.append(head);
      i += 2;
      while (i < lines.length && lines[i].includes('|') && lines[i].trim()) {
        const row = make('tr');
        const cells = tableCells(lines[i]);
        header.forEach((_, column) => { const td = make('td'); if (align[column]) td.setAttribute('align', align[column]); cellContent(td, cells[column] || ''); row.append(td); });
        table.append(row);
        i += 1;
      }
      i -= 1;
      const scroller = make('div', 'result-table-box');
      scroller.append(table);
      box.append(scroller);
    }
    flush();
  }

  // Claude's suggested next prompt, above the text box: a click puts it there, to send or change.
  function renderSuggestion() {
    const screen = view.screen;
    const text = (screen && screen.id === view.selected && screen.suggestion) || '';
    const chip = $('suggestion');
    chip.hidden = !text || $('text').value !== '';
    chip.textContent = text ? 'Claude suggests: ' + text : '';
    chip.dataset.text = text;
  }

  // The choices of an open dialog as buttons with Claude's own words, and the text box as the
  // place for an own answer when the question has one.
  function renderDialog() {
    const dialog = (view.screen && view.screen.id === view.selected && view.screen.dialog) || null;
    const choices = dialog ? dialog.choices : [];
    const drawn = JSON.stringify(choices);
    const box = $('choices');
    if (drawn !== view.choices) {
      view.choices = drawn;
      box.replaceChildren();
      for (const choice of choices) {
        // A numbered choice is picked with its digit; one without a number by its place in the list.
        const label = choice.key ? choice.key + '. ' + choice.label : choice.label;
        const button = make('button', choice.selected ? 'selected' : '', label);
        button.type = 'button';
        button.addEventListener('click', async () => {
          const bind = view.screen ? view.screen.bind : null;
          if (choice.key) await pressKey(choice.key, label); else await chooseChoice(choice);
          // Picking a choice answers the dialog: the text box is for prompts again at once, without
          // waiting for the next look at the screen. ("Type something." only moves to the text row.)
          if (bind !== null && !/^type something/i.test(choice.label)) {
            view.answered = { bind, until: Date.now() + 4000 };
            if (view.screen && view.screen.bind === bind) view.screen.dialog = null;
            renderDialog();
          }
        });
        box.append(button);
      }
    }
    box.hidden = choices.length === 0;
    // While Claude works, text is queued; "Send now" is Claude's way around the queue.
    const s = current();
    $('btn-now').hidden = !(s && s.kind === 'busy');
    const own = ownAnswerOpen();
    $('text').placeholder = own
      ? 'Your own answer…'
      : 'Message Claude…';
    $('btn-send').textContent = own ? 'Answer' : 'Send';
  }

  // A choice of a dialog that has no numbers: clb moves the cursor to it and presses Enter.
  async function chooseChoice(choice) {
    const id = view.selected;
    if (!id || !view.screen) return;
    try {
      const done = await api('choose', { id, number: choice.number, label: choice.label, bind: view.screen.bind });
      toast('Picked: ' + done.picked);
    } catch (error) {
      failed(error);
    }
    setTimeout(() => { refreshScreen(); refreshState(); }, 400);
  }

  // A question is open and it takes an own answer. (The state and the choices come from the same
  // look at the screen, so they always fit together.)
  function ownAnswerOpen() {
    const screen = view.screen;
    return !!(screen && screen.id === view.selected && screen.kind === 'waiting' && screen.dialog && screen.dialog.own_answer);
  }

  let screenBusy = false;
  // The screen box in characters: the session's terminal is given that size while it is shown
  // here, as in a Terminal window, so that Claude's screen fills the box. (A tab that is not
  // looked at asks for nothing; the session gets its own size back a while later.)
  const viewer = Math.random().toString(36).slice(2, 10);
  let measureCanvas = null;
  function boxSize() {
    const pre = $('screen');
    if (document.hidden || pre.hidden || !pre.clientWidth) return null;
    const style = getComputedStyle(pre);
    measureCanvas = measureCanvas || document.createElement('canvas');
    const pen = measureCanvas.getContext('2d');
    pen.font = style.font;
    const char = pen.measureText('M'.repeat(100)).width / 100;
    const line = parseFloat(style.lineHeight) || parseFloat(style.fontSize) * 1.35;
    if (!char || !line) return null;
    const across = pre.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight);
    const down = pre.clientHeight - parseFloat(style.paddingTop) - parseFloat(style.paddingBottom);
    // One column less: a line that just fits never makes the box scroll sideways.
    return { cols: Math.floor(across / char) - 1, rows: Math.floor(down / line) };
  }

  async function refreshScreen() {
    const id = view.selected;
    if (!id || view.tab !== 'screen' || view.stopped || screenBusy) return;
    const s = current();
    if (s && s.kind === 'ended') return;
    screenBusy = true;
    try {
      const size = boxSize();
      const data = await api('screen', Object.assign({ id, history: view.history, viewer }, size || {}));
      if (id !== view.selected) return;
      // A look that was already on its way when a question was answered still shows that question.
      if (view.answered && data.bind === view.answered.bind && Date.now() < view.answered.until) data.dialog = null;
      view.screen = data;
      const pre = $('screen');
      if (data.size) pre.dataset.size = data.size.join('x');
      const text = data.on_screen ? (data.text || '') : 'This session has ended.';
      const before = pre.scrollHeight;
      if (pre.textContent !== text) pre.textContent = text;
      if (view.grown && data.history >= view.grown) {
        // Earlier lines were added above: stay on the line that was at the top.
        pre.scrollTop = Math.max(0, pre.scrollHeight - before);
        view.grown = 0;
      } else if (view.follow) {
        // Keep the newest lines in view, also when the screen's box got smaller (a notice appeared
        // above it), unless the person scrolled up to read.
        pre.scrollTop = pre.scrollHeight;
      }
      // Claude's full-screen mode keeps the conversation inside Claude: its own keys scroll it.
      $('fs-scroll').hidden = !data.fullscreen || view.tab !== 'screen';
      $('history-box').hidden = !!data.fullscreen || view.tab !== 'screen';
      renderSuggestion();
      labelled($('p-mode'), 'Mode: ', data.mode || 'not known yet');
      renderDialog();
    } catch (error) {
      if (error.status !== 404) failed(error);
    } finally {
      screenBusy = false;
      if (view.again) { view.again = false; refreshScreen(); }
    }
  }

  let stateBusy = false;
  // After a change: the state as it is now. (A look that was already under way may have started
  // before the change, so it is waited for, and the state is asked for again.)
  async function freshState() {
    for (let i = 0; i < 100 && stateBusy; i += 1) await new Promise((done) => setTimeout(done, 50));
    await refreshState();
  }

  async function refreshState() {
    if (view.stopped || stateBusy) return;
    stateBusy = true;
    try {
      view.data = await api('state');
      setConnected(true);
      orderSettled();
      $('version').textContent = 'v' + view.data.version;
      if ($('dlg-telegram').open && !pairTimer) renderTelegram(view.data.telegram);
      if (view.selected && !current()) view.selected = '';
      pruneDrafts();
      renderHello();
      renderKeyboard();
      renderFolds();
      renderSnippets();
      renderMachines();
      renderAccounts();
      renderWorkspaces();
      renderSessions();
      renderPanel();
      renderDialog();
    } catch (error) {
      failed(error);
    } finally {
      stateBusy = false;
    }
  }

  // ---- keys --------------------------------------------------------------------------------------
  const KEYS = [
    ['1', '1'], ['2', '2'], ['3', '3'], ['4', '4'], null,
    ['↑', 'up'], ['↓', 'down'], ['←', 'left'], ['→', 'right'], null,
    ['Enter', 'enter'], ['Esc', 'esc'], ['Tab', 'tab'], ['⇧Tab', 'stab'], ['Space', 'space'], ['⌫', 'bs'],
  ];
  // The rest of what `clb key` can press.
  const MORE_KEYS = [
    ['5', '5'], ['6', '6'], ['7', '7'], ['8', '8'], ['9', '9'], ['0', '0'], null,
    ['PgUp', 'pgup'], ['PgDn', 'pgdn'], ['Start', 'top'], ['Latest', 'bottom'], null,
    ['Send now', 'now'],
  ];
  // The keyboard's own keys, when the screen is clicked.
  const KEYBOARD = {
    ArrowUp: ['↑', 'up'], ArrowDown: ['↓', 'down'], ArrowLeft: ['←', 'left'], ArrowRight: ['→', 'right'],
    Enter: ['Enter', 'enter'], Escape: ['Esc', 'esc'], ' ': ['Space', 'space'], Backspace: ['⌫', 'bs'],
    PageUp: ['PgUp', 'pgup'], PageDown: ['PgDn', 'pgdn'],
  };

  function keyButtons(box, keys) {
    for (const entry of keys) {
      if (!entry) { box.append(make('span', 'gap')); continue; }
      const button = make('button', '', entry[0]);
      button.type = 'button';
      button.title = 'Press ' + entry[0] + ' in the session';
      button.addEventListener('click', () => {
        pressKey(entry[1], entry[0]);
        // The keyboard follows: the next key press is for the screen, not for this button again.
        if (keyboardOn()) $('screen').focus({ preventScroll: true });
      });
      box.append(button);
    }
  }

  function buildKeypad() {
    keyButtons($('keypad'), KEYS);
    const more = make('button', '', 'More keys');
    more.type = 'button';
    more.id = 'btn-more-keys';
    more.setAttribute('aria-expanded', 'false');
    more.addEventListener('click', () => {
      const box = $('keypad-more');
      box.hidden = !box.hidden;
      more.setAttribute('aria-expanded', String(!box.hidden));
    });
    $('keypad').append(make('span', 'gap'), more);
    keyButtons($('keypad-more'), MORE_KEYS);
  }

  // With the screen clicked, the keyboard presses the same keys in the session.
  // The folding parts of the list stay as they were left, also after the page is opened again.
  const FOLDS = [['ended-box', 'closed_open'], ['others-box', 'others_open']];

  // What was just folded or unfolded here, until the server's settings say the same. (A look at
  // the state that was already under way when it was clicked still has the old setting; it must
  // not unfold the box again.)
  const foldWanted = {};

  function renderFolds() {
    const saved = (view.data && view.data.settings) || {};
    for (const [id, key] of FOLDS) {
      if (key in foldWanted && saved[key] === foldWanted[key]) delete foldWanted[key];
      const want = key in foldWanted ? foldWanted[key] : saved[key];
      if (typeof want === 'boolean' && $(id).open !== want) $(id).open = want;
    }
  }

  async function foldChanged(id, key) {
    const saved = (view.data && view.data.settings) || {};
    const open = $(id).open;
    const want = key in foldWanted ? foldWanted[key] : saved[key];
    // (Setting it from what was saved also fires this: nothing to save then.)
    if (want === open) return;
    foldWanted[key] = open;
    try {
      const now = await api('settings-save', { [key]: open });
      if (view.data) view.data.settings = now;
    } catch (error) { failed(error); }
  }

  // "Keyboard to the screen": on unless it was switched off in Settings.
  const keyboardOn = () => !(view.data && view.data.settings && view.data.settings.keyboard === false);

  async function setKeyboard(on) {
    try {
      const saved = await api('settings-save', { keyboard: !!on });
      if (view.data) view.data.settings = saved;
      renderKeyboard();
      toast(on ? 'Keyboard goes to the screen' : 'Keyboard no longer goes to the screen');
    } catch (error) { failed(error); }
  }

  // ---- the most sessions that may run at once (max_sessions in the config file) ---------------------
  // `fresh`: the dialog is being opened, so the field shows what is saved (not while it is edited).
  function renderMax(fresh) {
    if (!view.data) return;
    const running = view.data.sessions.filter((s) => s.kind !== 'ended').length;
    const box = $('set-max');
    box.max = String(view.data.max_sessions_ceiling || 500);
    if (fresh) {
      box.value = String(view.data.max_sessions);
      $('max-error').hidden = true;
    }
    $('max-hint').textContent = running + ' of ' + view.data.max_sessions + ' are running now. A new, resumed or moved session is refused at the limit. Each one is a Claude process of its own on this Mac.';
  }

  async function saveMax(event) {
    event.preventDefault();
    const error = $('max-error');
    error.hidden = true;
    const max = Number($('set-max').value);
    const top = (view.data && view.data.max_sessions_ceiling) || 500;
    if (!Number.isInteger(max) || max < 1 || max > top) {
      error.textContent = 'A whole number from 1 to ' + top + '.';
      error.hidden = false;
      return;
    }
    $('max-save').disabled = true;
    try {
      const saved = await api('max-sessions', { max });
      await freshState();
      renderMax(true);
      toast('Up to ' + saved.max_sessions + ' sessions can run at once');
    } catch (problem) {
      error.textContent = problem.message;
      error.hidden = false;
    } finally {
      $('max-save').disabled = false;
    }
  }

  function renderKeyboard() {
    const on = keyboardOn();
    $('btn-kbd').setAttribute('aria-pressed', String(on));
    $('btn-kbd').title = 'Keyboard to the screen: ' + (on ? 'on' : 'off') + ' (↑ ↓ ← → Tab Space go to the session)';
    $('set-keyboard').checked = on;
    document.body.classList.toggle('kbd-on', on);
  }

  // The keys that go to the session from anywhere on the page, as long as nothing has the focus:
  // moving and choosing, nothing that answers or stops. (Enter, Esc, ⌫ and the digits need a click
  // on the screen first.)
  const FREE_KEYS = {
    ArrowUp: ['↑', 'up'], ArrowDown: ['↓', 'down'], ArrowLeft: ['←', 'left'], ArrowRight: ['→', 'right'],
    ' ': ['Space', 'space'], PageUp: ['PgUp', 'pgup'], PageDown: ['PgDn', 'pgdn'],
  };

  function freeKey(event) {
    if (!keyboardOn() || event.defaultPrevented) return;
    if (event.metaKey || event.ctrlKey || event.altKey || event.isComposing) return;
    // A field, a button or the screen itself has the focus: that one decides.
    if (document.activeElement && document.activeElement !== document.body) return;
    if (document.querySelector('dialog[open]')) return;
    const s = current();
    if (!s || !s.alive || view.tab !== 'screen') return;
    let entry = FREE_KEYS[event.key];
    if (event.key === 'Tab') entry = event.shiftKey ? ['⇧Tab', 'stab'] : ['Tab', 'tab'];
    if (!entry) return;
    event.preventDefault();
    // From here on the screen has the keyboard, so Enter can follow.
    $('screen').focus({ preventScroll: true });
    pressKey(entry[1], entry[0]);
  }

  function keyboardKey(event) {
    if (!keyboardOn()) return;
    if (event.metaKey || event.ctrlKey || event.altKey || event.isComposing) return;
    let entry = KEYBOARD[event.key];
    if (event.key === 'Tab') entry = event.shiftKey ? ['⇧Tab', 'stab'] : ['Tab', 'tab'];
    if (/^[0-9]$/.test(event.key)) entry = [event.key, event.key];
    if (!entry) return;
    event.preventDefault();
    pressKey(entry[1], entry[0]);
  }

  async function pressKey(code, label) {
    const id = view.selected;
    if (!id) return;
    // The key is for the screen that is shown now. If that screen is out of date the server
    // presses nothing and this page shows the new one.
    if (!view.screen || view.screen.id !== id) await refreshScreen();
    if (!view.screen) return;
    try {
      await api('key', { id, key: code, bind: view.screen.bind });
      toast('Pressed ' + label);
    } catch (error) {
      if (error.data && error.data.stale) toast('The screen changed, so nothing was pressed. Look again, then press.', true);
      else failed(error);
    }
    setTimeout(() => { refreshScreen(); refreshState(); }, 350);
  }

  // ---- typing ------------------------------------------------------------------------------------
  // `now`: with Claude's "send now" keys (Ctrl+X Ctrl+S), so that it is not queued behind the
  // running step. With nothing written, only those keys: what is queued already is taken now.
  async function sendText(force, now) {
    const id = view.selected;
    const box = $('text');
    const text = force ? view.held : box.value;
    if (id && now && (!text || !text.trim())) { pressKey('now', 'Send now'); return; }
    if (!id || !text || !text.trim()) return;
    const message = messageOf(text);
    if (!message) { toast('A file is still on its way to the Mac. Send again in a moment.', true); return; }
    $('btn-send').disabled = true;
    hideHints();
    try {
      if (!force && ownAnswerOpen()) {
        // The question's "Type something." choice takes the text.
        const bind = view.screen.bind;
        await api('answer', { id, text: message.text, files: message.files, bind });
        if (view.boxFor === id) { box.value = ''; saveDraft(); } else storeDraft(id, null);
        pruneBlocks();
        // That question is answered: the box is for prompts again, without waiting for the next look.
        view.answered = { bind, until: Date.now() + 4000 };
        if (view.screen && view.screen.id === id) view.screen.dialog = null;
        renderDialog();
        toast('Answered in your own words');
      } else {
        const sent = await api('send', { id, text: message.text, files: message.files, force: !!force, now: !!now });
        if (!force) {
          if (view.boxFor === id) { box.value = ''; saveDraft(); } else storeDraft(id, null);
        }
        resetRecall();
        view.held = null;
        pruneBlocks();
        $('btn-force').hidden = true;
        if (sent.queued) toast('Queued. "Send now" skips the queue.');
        else if (now) toast('Sent now');
        else if (sent.confirmed === false) toast('Typed, but the session has not reported it as sent. Check the screen.', true);
        else toast('Sent');
      }
    } catch (error) {
      if (error.data && error.data.stale) {
        toast('The screen changed, so nothing was sent. Look again, then send.', true);
      } else if (error.data && error.data.dialog) {
        // Nothing was typed. Keep the text so it can be sent on purpose after a look at the screen.
        view.held = text;
        $('btn-force').hidden = false;
        toast('Not sent: ' + error.message, true);
      } else {
        failed(error);
      }
    } finally {
      $('btn-send').disabled = false;
    }
    setTimeout(() => { refreshScreen(); refreshState(); }, 400);
  }

  // ---- files and pasted text in the message -------------------------------------------------------
  // As in Claude's own input box: a long paste is folded into "[Pasted text #N +K lines]" and
  // pasting the same text again unfolds it; a picture is "[Image #N]" and any other file
  // "[File #N name]". The marks are plain text in the box; view.blocks says what each stands for.
  // A file's bytes go to the Mac when it is put in (the browser never gives its path); the server
  // keeps it in ~/.clb/files and names it by its path when the message is sent.
  const FOLD_CHARS = 800;    // Claude folds a paste longer than this
  const FOLD_BREAKS = 3;     // or with at least this many line breaks
  const MAX_FILE = 32 * 1024 * 1024;
  const PICTURES = ['image/png', 'image/jpeg', 'image/gif', 'image/webp'];

  function blocksIn(text) {
    return [...view.blocks.values()].filter((b) => text.includes(b.mark));
  }

  // One count for all of them, as in Claude: [Image #1], [Pasted text #2 +30 lines], …
  function nextBlockNumber() {
    return blocksIn($('text').value).reduce((n, b) => Math.max(n, b.n), 0) + 1;
  }

  function insertInBox(text) {
    const box = $('text');
    box.focus();
    box.setRangeText(text, box.selectionStart, box.selectionEnd, 'end');
    box.dispatchEvent(new Event('input'));
  }

  function onPaste(event) {
    const data = event.clipboardData;
    if (!data) return;
    const files = [...data.files];
    if (files.length) {
      // A picture copied to the clipboard (a screenshot, say), or files copied in Finder.
      event.preventDefault();
      attachFiles(files);
      return;
    }
    const text = (data.getData('text/plain') || '').replace(/\r\n?/g, '\n');
    if (!text) return;
    // The same text again: the block it was folded into is unfolded, as in Claude.
    const same = blocksIn($('text').value).reverse().find((b) => b.kind === 'text' && b.content === text);
    if (same) {
      event.preventDefault();
      unfold(same);
      return;
    }
    const breaks = (text.match(/\n/g) || []).length;
    if (breaks < FOLD_BREAKS && text.length <= FOLD_CHARS) return; // short: it goes in as it is
    event.preventDefault();
    const n = nextBlockNumber();
    const mark = breaks ? '[Pasted text #' + n + ' +' + breaks + ' lines]' : '[Pasted text #' + n + ']';
    view.blocks.set(mark, { kind: 'text', n, mark, content: text });
    insertInBox(mark);
    toast('Paste it again to expand it');
  }

  function unfold(block) {
    const box = $('text');
    const at = box.value.indexOf(block.mark);
    if (at < 0) return;
    box.focus();
    box.setRangeText(block.content, at, at + block.mark.length, 'end');
    view.blocks.delete(block.mark);
    box.dispatchEvent(new Event('input'));
  }

  function takeOut(block) {
    const box = $('text');
    const at = box.value.indexOf(block.mark);
    if (at >= 0) {
      // With one space next to it, so that no double space is left.
      let end = at + block.mark.length;
      if (box.value[end] === ' ') end += 1;
      box.setRangeText('', at, end, 'end');
    }
    forget(block);
    box.dispatchEvent(new Event('input'));
  }

  function forget(block) {
    if (block.url) URL.revokeObjectURL(block.url);
    view.blocks.delete(block.mark);
  }

  // After a message is sent: what neither the box nor a held message names any more.
  function pruneBlocks() {
    const kept = $('text').value + '\n' + (view.held ? view.held : '');
    for (const block of [...view.blocks.values()]) if (!kept.includes(block.mark)) forget(block);
    renderBlocks();
  }

  async function uploadFile(file, name) {
    const response = await fetch('/api/upload?name=' + encodeURIComponent(name), {
      method: 'POST',
      headers: { 'Content-Type': 'application/octet-stream', 'X-Clb-Key': key },
      body: file,
    });
    let data = {};
    try { data = await response.json(); } catch (e) { /* not JSON */ }
    if (!response.ok) throw new Error(data.error || ('The server answered ' + response.status));
    return data;
  }

  function attachFiles(files) {
    if (!view.selected) { toast('Open a session first, then put the file into its message.', true); return; }
    for (const file of files) {
      if (file.size > MAX_FILE) { toast(file.name + ' is larger than 32 MB', true); continue; }
      if (!file.size) { toast((file.name || 'That') + ' is empty or a folder; only files can go into a message', true); continue; }
      const picture = PICTURES.includes(file.type);
      const name = file.name || (picture ? 'image.' + file.type.slice(6).replace('jpeg', 'jpg') : 'file');
      const n = nextBlockNumber();
      const mark = picture ? '[Image #' + n + ']' : '[File #' + n + ' ' + name + ']';
      const block = { kind: picture ? 'image' : 'file', n, mark, name, size: file.size, pending: true, url: picture ? URL.createObjectURL(file) : '' };
      const blocks = view.blocks;   // the session's own, which stays its own after a switch
      const owner = view.boxFor;
      blocks.set(mark, block);
      // With a space after it, as a terminal puts one after a dropped file's path.
      insertInBox(mark + ' ');
      uploadFile(file, name).then((kept) => {
        block.file = kept.file;
        block.pending = false;
        const first = block.mark;
        // The Mac knows a picture by its content: it may be a file after all, or the other way round.
        if (kept.image !== (block.kind === 'image')) {
          const box = $('text');
          const old = block.mark;
          block.kind = kept.image ? 'image' : 'file';
          block.mark = kept.image ? '[Image #' + block.n + ']' : '[File #' + block.n + ' ' + name + ']';
          blocks.delete(old);
          blocks.set(block.mark, block);
          const at = view.boxFor === owner ? box.value.indexOf(old) : -1;
          if (at >= 0) box.setRangeText(block.mark, at, at + old.length, 'preserve');
        }
        if (view.boxFor === owner) saveDraft();
        else fileIntoDraft(owner, first, block);
        renderBlocks();
      }).catch((error) => {
        toast(name + ' could not be put into the message: ' + error.message, true);
        if (view.boxFor === owner) takeOut(block);
        else blocks.delete(block.mark);
      });
    }
    renderBlocks();
  }

  function sizeText(bytes) {
    if (bytes < 1024) return bytes + ' B';
    if (bytes < 1024 * 1024) return Math.round(bytes / 1024) + ' KB';
    return (bytes / 1024 / 1024).toFixed(1) + ' MB';
  }

  // Under the box: what each mark in it stands for.
  function renderBlocks() {
    const list = $('blocks');
    const shown = blocksIn($('text').value);
    list.replaceChildren(...shown.map((block) => {
      const item = make('li', 'block ' + block.kind + (block.pending ? ' pending' : ''));
      if (block.kind === 'image' && block.url) {
        const picture = make('img');
        picture.src = block.url;
        picture.alt = '';
        item.append(picture);
      }
      item.append(make('span', 'block-mark', block.mark));
      if (block.kind === 'text') {
        const first = block.content.split('\n').find((l) => l.trim()) || '';
        item.append(make('span', 'block-about', first.length > 48 ? first.slice(0, 47) + '…' : first));
        item.title = block.content.length > 3000 ? block.content.slice(0, 3000) + '…' : block.content;
        const open = make('button', 'small', 'Expand');
        open.type = 'button';
        open.title = 'Put the whole text into the box (or paste it again)';
        open.addEventListener('click', () => unfold(block));
        item.append(open);
      } else {
        item.append(make('span', 'block-about', block.pending ? 'uploading…' : (block.kind === 'image' ? block.name + ' · ' : '') + sizeText(block.size)));
        item.title = block.name;
      }
      const out = make('button', 'small block-out', '×');
      out.type = 'button';
      out.setAttribute('aria-label', 'Take ' + block.mark + ' out of the message');
      out.addEventListener('click', () => takeOut(block));
      item.append(out);
      return item;
    }));
    list.hidden = shown.length === 0;
  }

  // The message as the server takes it: pasted text unfolded, and the kept file of each mark.
  // `null` while a file is still on its way to the Mac.
  function messageOf(text) {
    let out = text;
    const files = {};
    for (const block of blocksIn(text)) {
      if (block.kind === 'text') out = out.split(block.mark).join(block.content);
      else if (block.pending) return null;
      else files[block.mark] = block.file;
    }
    return { text: out, files };
  }

  // ---- Claude's own hints for /commands and @files ---------------------------------------------------
  // The word that hints are for: the word that ends at the caret, when it starts with "/" or "@".
  // Anywhere in the text, as in Claude: "look at @sr", "run /com", or a text that is only "/mo".
  function hintWord() {
    const box = $('text');
    const caret = box.selectionStart;
    const found = /(^|\s)([/@]\S*)$/.exec(box.value.slice(0, caret));
    return found ? { word: found[2], start: caret - found[2].length, end: caret } : null;
  }

  function hideHints() {
    clearTimeout(hintTimer);
    view.hints = [];
    view.hintsMore = false;
    view.hint = -1;
    $('hints').hidden = true;
    $('hints').replaceChildren();
  }

  function renderHints() {
    const list = $('hints');
    list.classList.remove('waiting');
    list.replaceChildren();
    view.hints.forEach((hint, i) => {
      const item = make('li');
      item.setAttribute('role', 'option');
      item.setAttribute('aria-selected', String(i === view.hint));
      item.append(make('span', 'hint-value', (hint.kind === 'path' ? '@' : '') + hint.value), make('span', 'hint-text', hint.description));
      // mousedown, so the text box does not lose the caret before the hint is taken
      item.addEventListener('mousedown', (event) => { event.preventDefault(); takeHint(i); });
      list.append(item);
    });
    if (view.hints.length >= 2 && !view.hintsMore) {
      // Claude shows a few rows at a time and scrolls with ↓; this reads further down its list.
      const more = make('li', 'hint-more');
      more.setAttribute('role', 'option');
      more.setAttribute('aria-selected', String(view.hint === view.hints.length));
      more.append(make('span', 'hint-value', 'More…'), make('span', 'hint-text', 'read further down Claude\'s list'));
      more.addEventListener('mousedown', (event) => { event.preventDefault(); moreHints(); });
      list.append(more);
    }
    list.hidden = view.hints.length === 0;
    // The marked row stays in view while ↑ ↓ go through a list that scrolls.
    const marked = list.children[view.hint];
    if (marked) marked.scrollIntoView({ block: 'nearest' });
  }

  let hintTimer = 0;
  let hintAsked = 0;   // counts the questions, so that only the answer to the last one is shown
  function askForHints(tabbed) {
    clearTimeout(hintTimer);
    const found = hintWord();
    const s = current();
    // Not while a dialog is open: asking means typing into the session's input box.
    if (!found || !s || !s.alive || s.headless || ['waiting', 'starting', 'attention'].includes(s.kind)) { hideHints(); return false; }
    const ask = async () => {
      const id = view.selected;
      const asked = ++hintAsked;
      try {
        const data = await api('hints', { id, text: found.word });
        const now = hintWord();
        if (asked !== hintAsked || id !== view.selected || !now || now.word !== found.word) return;
        view.hints = data.hints.filter((hint) => hint.kind !== 'other');
        view.hintsMore = false;
        view.hint = -1;
        renderHints();
        // Tab was pressed before the list came: it takes the first row, as Tab does in Claude.
        if (tabbed && view.hints.length) takeHint(0);
      } catch (error) { if (asked === hintAsked) hideHints(); }
    };
    // The rows that are shown are for what was written a moment ago: dimmed until the new ones come.
    $('hints').classList.add('waiting');
    // Tab asks at once; typing waits for a pause, so that each key does not ask again.
    if (tabbed) ask(); else hintTimer = setTimeout(ask, 250);
    return true;
  }

  // Tab in the box, as in Claude's own input box: the marked (or first) row of the list, the list
  // first when it has not come yet, or Claude's suggestion for an empty box.
  function tabKey(event) {
    if (event.key !== 'Tab' || event.shiftKey || event.altKey || event.ctrlKey || event.metaKey) return false;
    const box = $('text');
    if (hintWord()) {
      askForHints(true);
      return true;
    }
    const chip = $('suggestion');
    if (box.value === '' && !chip.hidden && chip.dataset.text) {
      chip.click();
      return true;
    }
    return false;
  }

  async function moreHints() {
    const found = hintWord();
    const id = view.selected;
    if (!found || !id) return;
    clearTimeout(hintTimer);
    view.hintsMore = true;
    renderHints();
    try {
      const data = await api('hints', { id, text: found.word, more: true });
      const now = hintWord();
      if (id !== view.selected || !now || now.word !== found.word) return;
      view.hints = data.hints.filter((hint) => hint.kind !== 'other');
      view.hint = -1;
      renderHints();
    } catch (error) { hideHints(); }
  }

  function takeHint(index) {
    if (index === view.hints.length && !view.hintsMore) { moreHints(); return; }
    const hint = view.hints[index];
    const found = hintWord();
    if (!hint || !found) return;
    const box = $('text');
    const folder = hint.kind === 'path' && hint.value.endsWith('/');
    // The choice goes into the text in place of the word, with a space behind it so that writing
    // can go on (none behind a folder: what is inside it comes next; none where one already is).
    const rest = box.value.slice(found.end);
    const spaced = /^\s/.test(rest);
    const insert = (hint.kind === 'command' ? hint.value : '@' + hint.value) + (folder || spaced ? '' : ' ');
    box.value = box.value.slice(0, found.start) + insert + rest;
    const caret = found.start + insert.length + (spaced && !folder ? 1 : 0);
    box.setSelectionRange(caret, caret);
    box.focus();
    hideHints();
    // A folder: show what is inside it next.
    if (folder) askForHints();
  }

  // Keys in the text box while the list is shown. Returns true when the key was used for the list.
  function hintKey(event) {
    if (!view.hints.length) return false;
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      const step = event.key === 'ArrowDown' ? 1 : -1;
      // The rows, and the "More…" row under them while it is shown.
      const rows = view.hints.length + (view.hints.length >= 2 && !view.hintsMore ? 1 : 0);
      view.hint = (view.hint + step + rows + (view.hint < 0 && step < 0 ? 1 : 0)) % rows;
      renderHints();
      return true;
    }
    if (event.key === 'Tab' || (event.key === 'Enter' && view.hint >= 0)) {
      takeHint(view.hint >= 0 ? view.hint : 0);
      return true;
    }
    if (event.key === 'Escape') {
      hideHints();
      return true;
    }
    return false;
  }

  // ---- new session -------------------------------------------------------------------------------
  let suggestTimer = 0;

  // `inSpace`: a workspace's key, for a new session in its folder: then only the account and the
  // name are asked.
  function openNew(inSpace) {
    const fixed = typeof inSpace === 'string' ? spaceOf(inSpace) : null;
    $('dlg-new').classList.toggle('in-space', !!fixed);
    // With one of the user's groups chosen, the new session goes into that group.
    const group = !fixed && isGroup(view.workspace) ? spaceOf(view.workspace) : null;
    $('new-title').textContent = fixed ? 'New session in ' + fixed.name : group ? 'New session in the group ' + group.name : 'New session';
    $('new-where').textContent = fixed ? fixed.path : '';
    const box = $('new-accounts');
    box.replaceChildren();
    // Config order; none is chosen for you.
    for (const account of shownAccounts()) {
      const label = make('label', 'choice');
      const radio = make('input');
      radio.type = 'radio';
      radio.name = 'account';
      radio.value = account.name;
      label.append(radio, make('span', 'choice-name', account.name), make('span', 'choice-usage', account.short));
      box.append(label);
    }
    const space = fixed || (view.data.workspaces || []).find((w) => w.key === view.workspace);
    $('new-path').value = space ? space.dir : '';
    $('new-name').value = '';
    $('new-flags').value = '';
    $('new-save-name').value = '';
    $('new-mode').value = 'new';
    $('new-attach').checked = false;
    $('new-error').hidden = true;
    renderSaved();
    suggest((view.data && view.data.recent) || []);
    $('dlg-new').showModal();
    if (fixed) $('new-name').focus();
  }

  // The folders saved under a name: one button to use each, and a small one to forget the name.
  function renderSaved() {
    const box = $('new-saved');
    box.replaceChildren();
    for (const folder of ((view.data && view.data.folders) || [])) {
      const chip = make('span', 'saved-folder' + (folder.exists ? '' : ' missing'));
      const use = make('button', 'use', folder.name);
      use.type = 'button';
      use.title = folder.exists ? folder.path : folder.path + ' (this folder no longer exists)';
      use.addEventListener('click', () => {
        // The name itself goes in the box, so the session is listed under that name.
        $('new-path').value = folder.name;
        $('new-path').focus();
        lookUpFolders();
      });
      const forget = make('button', 'forget', '×');
      forget.type = 'button';
      forget.title = 'Forget the name ' + folder.name;
      forget.setAttribute('aria-label', 'Forget the saved folder ' + folder.name);
      forget.addEventListener('click', async () => {
        if (!(await confirmBox('Forget the name “' + folder.name + '”? The folder ' + folder.path + ' itself is not touched.', 'Forget the name'))) return;
        try {
          await api('folder-rm', { name: folder.name });
          await freshState();
          renderSaved();
        } catch (error) { showNewError(error); }
      });
      chip.append(use, forget);
      box.append(chip);
    }
  }

  function showNewError(problem) {
    if (problem.status === 401) { $('dlg-new').close(); failed(problem); return; }
    const error = $('new-error');
    error.textContent = problem.message;
    error.hidden = false;
  }

  async function saveFolder() {
    $('new-error').hidden = true;
    try {
      const saved = await api('folder-add', { name: $('new-save-name').value, path: $('new-path').value });
      await freshState();
      renderSaved();
      $('new-save-name').value = '';
      $('new-path').value = saved.name;
      toast((saved.existed ? 'Updated ' : 'Saved ') + saved.name + ' → ' + saved.path);
    } catch (error) { showNewError(error); }
  }

  function suggest(items) {
    const list = $('new-suggest');
    list.replaceChildren();
    for (const path of items) {
      const button = make('button', '', path);
      button.type = 'button';
      button.addEventListener('click', () => {
        $('new-path').value = path;
        $('new-path').focus();
        // A folder (it ends with "/") or a saved name: show what is inside it next.
        lookUpFolders();
      });
      const item = make('li');
      item.append(button);
      list.append(item);
    }
  }

  async function lookUpFolders() {
    const typed = $('new-path').value;
    if (!typed.trim()) { suggest((view.data && view.data.recent) || []); return; }
    try {
      const data = await api('dirs', { path: typed });
      if ($('new-path').value === typed) suggest(data.items || []);
    } catch (error) { /* suggestions are optional */ }
  }

  async function startNew(event) {
    event.preventDefault();
    const chosen = document.querySelector('#new-accounts input:checked');
    const error = $('new-error');
    error.hidden = true;
    if (!chosen) { error.textContent = 'Choose an account.'; error.hidden = false; return; }
    const request = {
      account: chosen.value,
      path: $('new-path').value,
      name: $('new-name').value,
      mode: $('new-mode').value,
      flags: $('new-flags').value,
      attach: $('new-attach').checked,
    };
    $('new-start').disabled = true;
    try {
      let made;
      try {
        made = await api('new', request);
      } catch (problem) {
        // Flags that switch the permission prompts off are only used after a clear yes.
        if (!(problem.data && problem.data.risky)) throw problem;
        const flags = problem.data.risky.join(', ');
        const yes = await confirmBox('With ' + flags + ' Claude can act in this session without asking you first. Start the session with it?', 'Start without those checks');
        if (!yes) return;
        made = await api('new', Object.assign({ risky: true }, request));
      }
      const group = !$('dlg-new').classList.contains('in-space') && isGroup(view.workspace) ? view.workspace : '';
      if (group) {
        try { await api('ws-group', { key: group, ids: [made.id] }); } catch (error) { failed(error); }
      }
      $('dlg-new').close();
      await freshState();
      setTab('screen');
      select(made.id);
      if (made.opened === false) toast('Started ' + made.id + ', but the Terminal window could not be opened', true);
      else toast('Started ' + made.id + (made.opened ? ' and opened it in a Terminal window' : ''));
    } catch (problem) {
      showNewError(problem);
    } finally {
      $('new-start').disabled = false;
    }
  }

  // ---- model and mode (`clb model`, `clb mode`) ---------------------------------------------------------
  async function nextMode() {
    const id = view.selected;
    $('btn-mode').disabled = true;
    try {
      const done = await api('mode', { id });
      toast('Mode: ' + done.mode);
      labelled($('p-mode'), 'Mode: ', done.mode);
    } catch (problem) {
      if (problem.data && problem.data.dialog) toast('Not changed: ' + problem.message, true);
      else failed(problem);
    } finally {
      $('btn-mode').disabled = false;
    }
    setTimeout(refreshScreen, 300);
  }

  function openModel() {
    const s = current();
    if (!s) return;
    $('model-now').textContent = 'It runs on ' + (s.model || 'a model that is not known yet') + ' now.';
    $('model-name').value = '';
    $('model-error').hidden = true;
    $('dlg-model').showModal();
  }

  // With a name: change to it. Without: Claude shows its own list on the session's screen.
  async function changeModel(name) {
    const id = view.selected;
    $('model-error').hidden = true;
    try {
      const done = await api('model', { id, name });
      $('dlg-model').close();
      if (done.list) toast('Claude shows its models on the screen. Choose with ↑ ↓ and Enter.');
      else toast(done.queued ? 'Claude is busy; the model changes after the current turn' : 'Asked Claude to change the model to ' + name);
      setTab('screen');
      setTimeout(() => { refreshScreen(); refreshState(); }, 900);
    } catch (problem) {
      if (problem.status === 401) { $('dlg-model').close(); failed(problem); return; }
      $('model-error').textContent = problem.message;
      $('model-error').hidden = false;
    }
  }

  // ---- names and resuming (`clb rename`, `clb resume`) ------------------------------------------------
  function openRename() {
    const s = current();
    if (!s) return;
    // Start from the name it has, so a small change is easy.
    $('rename-name').value = s.name;
    $('rename-error').hidden = true;
    $('rename-auto').hidden = s.named_by !== 'you';
    $('dlg-rename').showModal();
    $('rename-name').select();
  }

  async function saveName(name) {
    const id = view.selected;
    $('rename-error').hidden = true;
    try {
      const done = await api('rename', { id, name });
      $('dlg-rename').close();
      toast((name ? 'Named: ' : 'Automatic name: ') + done.name + (done.note ? '. Note: ' + done.note : ''), !!done.note);
      refreshState();
      setTimeout(refreshScreen, 600);
    } catch (problem) {
      if (problem.status === 401) { $('dlg-rename').close(); failed(problem); return; }
      $('rename-error').textContent = problem.message;
      $('rename-error').hidden = false;
    }
  }

  async function resumeById(id, button) {
    if (button) button.disabled = true;
    try {
      let made;
      try {
        made = await api('resume', { id });
      } catch (problem) {
        // It was started with flags that switch the permission prompts off: ask again.
        if (!(problem.data && problem.data.risky)) throw problem;
        const yes = await confirmBox('This session was started with ' + problem.data.risky.join(', ') + ', so Claude can act in it without asking you first. Resume it that way?', 'Resume without those checks');
        if (!yes) return;
        made = await api('resume', { id, risky: true });
      }
      carryDraft(id, made.id);
      await freshState();
      setTab('screen');
      select(made.id);
      toast('Resumed as ' + made.id);
    } catch (error) {
      failed(error);
    } finally {
      if (button) button.disabled = false;
    }
  }

  // ---- moving to another account (`clb move`) ------------------------------------------------------
  // The accounts it can go on under: shown in clb, not its own, not one that runs headless only
  // (Claude's question about the move needs a screen), and not one known to be logged out.
  function openMove() {
    const s = current();
    if (!s) return;
    $('move-what').textContent = s.id + ' · ' + s.name + ' is on ' + s.account + (s.alive ? ' and running: it is closed first, and a turn that is running stops.' : '.');
    const box = $('move-accounts');
    box.replaceChildren();
    const others = shownAccounts().filter((a) => a.name !== s.account && !a.api && view.logins[a.name] !== false);
    for (const account of others) {
      const label = make('label', 'choice');
      const radio = make('input');
      radio.type = 'radio';
      radio.name = 'move-account';
      radio.value = account.name;
      label.append(radio, make('span', 'choice-name', account.name), make('span', 'choice-usage', account.short));
      box.append(label);
    }
    $('move-error').textContent = others.length ? '' : 'There is no other account to move it to.';
    $('move-error').hidden = others.length > 0;
    $('move-go').disabled = others.length === 0;
    $('dlg-move').showModal();
  }

  async function moveSession() {
    const id = view.selected;
    const chosen = document.querySelector('#move-accounts input:checked');
    $('move-error').hidden = true;
    if (!chosen) {
      $('move-error').textContent = 'Choose the account to go on under.';
      $('move-error').hidden = false;
      return;
    }
    $('move-go').disabled = true;
    try {
      let made;
      try {
        made = await api('move', { id, account: chosen.value });
      } catch (problem) {
        // It was started with flags that switch the permission prompts off: ask again.
        if (!(problem.data && problem.data.risky)) throw problem;
        const yes = await confirmBox('This session was started with ' + problem.data.risky.join(', ') + ', so Claude can act in it without asking you first. Move it that way?', 'Move without those checks');
        if (!yes) return;
        made = await api('move', { id, account: chosen.value, risky: true });
      }
      $('dlg-move').close();
      carryDraft(id, made.id);
      await freshState();
      setTab('screen');
      select(made.id);
      toast('Moved to ' + made.account + ' as ' + made.id + (made.asks ? ': answer Claude\'s question below' : ''));
    } catch (problem) {
      if (problem.status === 401) { $('dlg-move').close(); failed(problem); return; }
      $('move-error').textContent = problem.message;
      $('move-error').hidden = false;
    } finally {
      $('move-go').disabled = false;
    }
  }

  async function forgetById(id) {
    try {
      await api('forget', { id });
      if (view.selected === id) view.selected = '';
      toast('Forgotten');
    } catch (error) { failed(error); }
    refreshState();
  }

  async function forgetAllClosed() {
    const closed = view.data ? view.data.sessions.filter((s) => s.kind === 'ended').length : 0;
    if (!(await confirmBox('Forget all ' + closed + ' closed sessions? They can then no longer be resumed from here. The conversations stay in Claude\'s own history.', 'Forget all'))) return;
    try {
      const done = await api('forget-ended');
      if (current() && current().kind === 'ended') view.selected = '';
      toast('Forgot ' + done.forgotten + (done.forgotten === 1 ? ' closed session' : ' closed sessions'));
    } catch (error) { failed(error); }
    refreshState();
  }

  // ---- check and setup (`clb doctor`, `clb accounts --check`, `clb accounts --rescan`, `clb gui --stop`) ----
  let checking = false;
  async function runChecks() {
    if (checking) return;
    checking = true;
    $('setup-again').disabled = true;
    $('checks-summary').className = 'summary';
    $('checks-summary').textContent = 'Checking…';
    try {
      const report = await api('doctor');
      view.logins = {};
      for (const login of report.logins) view.logins[login.name] = login.logged_in;
      const list = $('checks');
      list.replaceChildren();
      for (const check of report.checks) {
        const item = make('li', check.level);
        item.append(make('span', 'mark', check.level), make('span', '', check.text));
        list.append(item);
      }
      $('checks-summary').textContent = report.problems ? report.problems + (report.problems === 1 ? ' problem' : ' problems') : 'All good';
      $('checks-summary').classList.add(report.problems ? 'bad' : 'good');
      if (view.data) renderAccounts();
    } catch (error) {
      $('checks-summary').textContent = 'The check could not be run.';
      failed(error);
    } finally {
      checking = false;
      $('setup-again').disabled = false;
    }
  }

  function openSetup() {
    $('setup-version').textContent = 'clb ' + (view.data ? view.data.version : '') + ', served only on this Mac at ' + location.host + '.';
    $('rescan-result').textContent = '';
    $('dlg-setup').showModal();
    runChecks();
  }

  async function rescanAccounts() {
    $('setup-rescan').disabled = true;
    $('rescan-result').textContent = 'Looking…';
    try {
      const found = await api('accounts-rescan');
      $('rescan-result').textContent = found.added.length ? 'Added: ' + found.added.join(', ') : 'No new logged-in account was found.';
      await freshState();
      if (found.added.length) runChecks();
    } catch (error) {
      $('rescan-result').textContent = '';
      failed(error);
    } finally {
      $('setup-rescan').disabled = false;
    }
  }

  async function stopPage() {
    if (!(await confirmBox('Stop serving this page? No session is closed. To use the page again, run clb gui in a terminal.', 'Stop the page'))) return;
    try { await api('stop-page'); } catch (error) { /* it may already be gone */ }
    if ($('dlg-setup').open) $('dlg-setup').close();
    gate('The page was stopped from here. The sessions keep running.');
  }

  // ---- every account on this Mac (`clb accounts --all`, `add`, `login`, `show`, `hide`) ---------------
  let allAccounts = null;   // the last answer of "accounts-all"
  let accountsBusy = false;

  // The folder a new account gets: claude7 → ~/.claude-account-7, work → ~/.claude-account-work.
  function folderFor(name) {
    const provider = $('acc-provider').value;
    const rest = name.startsWith(provider) ? name.slice(provider.length).replace(/^[-_]+/, '') : name;
    return '~/.' + provider + '-account-' + (rest || name);
  }

  async function loadAllAccounts() {
    if (accountsBusy) return;
    accountsBusy = true;
    $('acc-loading').hidden = false;
    $('acc-refresh').disabled = true;
    try {
      allAccounts = await api('accounts-all');
      // What was just asked is the newest word on who is logged in: the cards show it too.
      for (const a of allAccounts.accounts) if (a.in_config && a.logged_in !== null) view.logins[a.name] = a.logged_in;
      if (view.data) renderAccounts();
      renderAllAccounts();
    } catch (error) {
      failed(error);
    } finally {
      accountsBusy = false;
      $('acc-loading').hidden = true;
      $('acc-refresh').disabled = false;
    }
  }

  function openAccounts() {
    if ($('dlg-setup').open) $('dlg-setup').close();
    $('acc-error').hidden = true;
    $('acc-done').hidden = true;
    if (!allAccounts) $('acc-list').replaceChildren();
    $('dlg-accounts').showModal();
    loadAllAccounts();
  }

  function renderAllAccounts() {
    const list = $('acc-list');
    list.replaceChildren();
    for (const a of allAccounts.accounts) {
      const row = make('li', 'acc-row' + (a.shown ? '' : ' off'));
      const toggle = make('label', 'switch');
      const box = make('input');
      box.type = 'checkbox';
      box.checked = a.shown;
      box.setAttribute('role', 'switch');
      box.setAttribute('aria-label', 'Show ' + a.name + ' in clb');
      toggle.title = a.shown ? 'Shown in clb. Switch it off to hide it.' : 'Not shown in clb. Switch it on to show it.';
      box.addEventListener('change', () => setShown(a, box.checked, box));
      toggle.append(box);

      const who = make('div', 'acc-who');
      const name = make('span', 'acc-name', a.provider === 'codex' ? a.name + ' · Codex' : a.name);
      if (a.in_config) name.prepend(make('i', 'dot ' + accountColour(a.name)));
      who.append(name, make('span', 'acc-folder', a.folder));

      if (a.provider === 'codex' && a.in_config) {
        const label = make('label', 'hint');
        const approve = make('input');
        approve.type = 'checkbox';
        approve.checked = a.auto_approve;
        approve.setAttribute('aria-label', 'Auto-approve for ' + a.name);
        approve.addEventListener('change', async () => {
          const on = approve.checked;
          approve.disabled = true;
          try {
            if (on && !(await confirmBox('Skip command approval prompts for new ' + a.name + ' sessions, including Telegram launches? Codex keeps its configured sandbox. Running sessions stay unchanged.', 'Enable auto-approve'))) return;
            const result = await api('account-auto-approve', {name: a.name, on});
            a.auto_approve = result.auto_approve;
            await freshState();
          } catch (error) {
            failed(error);
          } finally {
            approve.checked = a.auto_approve;
            approve.disabled = false;
          }
        });
        label.append(approve, ' Auto-approve');
        who.append(label);
      }

      const command = a.command ? make('code', '', a.command) : make('span', 'hint acc-command-none', 'no command');
      command.title = a.command ? 'Runs Claude under this account in a terminal' : 'No shell command runs Claude under this account';

      const login = make('div', 'acc-login');
      if (!a.exists) {
        login.append(make('span', 'badge quiet', 'never used'));
      } else if (a.logged_in === true) {
        login.append(make('span', 'acc-email', a.email || 'logged in'));
        if (a.plan) login.append(make('span', 'chip plain', a.plan));
      } else if (a.logged_in === false) {
        login.append(make('span', 'badge', 'not logged in'));
      } else {
        login.append(make('span', 'hint', 'login not checked'));
      }

      const end = make('div', 'acc-end');
      if (a.running) {
        const running = make('span', 'tally busy', String(a.running));
        running.title = a.running + (a.running === 1 ? ' session runs' : ' sessions run') + ' under this account';
        end.append(running);
      }
      if (a.logged_in !== true) {
        const button = make('button', 'small', 'Log in');
        button.type = 'button';
        button.title = 'Login for this account, in a Terminal window and your browser';
        button.addEventListener('click', () => loginAccount(a.name, button));
        end.append(button);
      }
      row.append(toggle, who, command, login, end);
      list.append(row);
    }
    if (!allAccounts.accounts.length) list.append(make('li', 'hint', 'No account was found on this Mac.'));
    renderAddForm();
  }

  // The add form: the next free name as the suggestion, and where its folder and command go.
  function renderAddForm() {
    if (!allAccounts) return;
    $('acc-name').placeholder = $('acc-provider').value === 'codex' ? allAccounts.next_codex : allAccounts.next.name;
    const name = $('acc-name').value.trim() || $('acc-name').placeholder;
    $('acc-dir').placeholder = folderFor(name);
    $('acc-command').disabled = !allAccounts.rc;
    if (!allAccounts.rc) $('acc-command').checked = false;
    $('acc-command-text').textContent = allAccounts.rc
      ? 'Add the command ' + name + ' to ' + allAccounts.rc
      : 'clb writes shell commands for zsh and bash only';
  }

  // `clb accounts show` / `clb accounts hide`
  async function setShown(account, shown, box) {
    box.disabled = true;
    try {
      const done = await api('account-show', { name: account.name, shown });
      account.shown = shown;
      account.in_config = account.in_config || shown;
      if (account.logged_in !== null) view.logins[done.name] = account.logged_in;
      toast((shown ? done.name + ' is shown in clb' : done.name + ' is hidden in clb' + (account.running ? '; its running sessions go on' : '')) + (done.note ? '. ' + done.note : ''));
      await freshState();
      renderAllAccounts();
    } catch (error) {
      box.checked = !shown;
      failed(error);
    } finally {
      box.disabled = false;
    }
  }

  // `clb accounts add`
  async function addAccount(event) {
    event.preventDefault();
    if (!allAccounts) return;
    const error = $('acc-error');
    error.hidden = true;
    $('acc-done').hidden = true;
    $('acc-add').disabled = true;
    try {
      const made = await api('account-add', {
        name: $('acc-name').value.trim() || $('acc-name').placeholder,
        provider: $('acc-provider').value,
        dir: $('acc-dir').value,
        command: $('acc-command').checked,
      });
      $('acc-name').value = '';
      $('acc-dir').value = '';
      let note = made.name + ' is added, with its own folder ' + made.folder + (made.folder_existed ? ' (it was there already)' : '') + '.';
      if (made.command && made.rc) note += ' The command ' + made.command + ' is in ' + made.rc + ': open a new terminal to use it.';
      else if (made.command) note += ' The command ' + made.command + ' runs it already.';
      if (made.note) note += ' ' + made.note.charAt(0).toUpperCase() + made.note.slice(1) + '.';
      note += ' Now press Log in on its row.';
      $('acc-done').textContent = note;
      $('acc-done').hidden = false;
      toast('Added ' + made.name);
      await freshState();
      await loadAllAccounts();
    } catch (problem) {
      if (problem && problem.status === 401) { failed(problem); return; }
      error.textContent = problem.message;
      error.hidden = false;
      error.scrollIntoView({ block: 'nearest' });
    } finally {
      $('acc-add').disabled = false;
    }
  }

  // `clb accounts login`, in a Terminal window: Claude's login goes on in the browser on this Mac.
  async function loginAccount(name, button) {
    if (button) button.disabled = true;
    try {
      await api('account-login', { name });
      toast('Login for ' + name + ' is open in a Terminal window. Finish it in your browser, then press Check again.');
    } catch (error) {
      failed(error);
    } finally {
      if (button) button.disabled = false;
    }
  }

  // ---- telegram (`clb serve -d`, `clb stop`, `clb pair`, `clb lock`, `clb unlock`) -----------------------
  let pairTimer = 0;

  function statusRow(list, label, text, tone) {
    list.append(make('dt', '', label), make('dd', tone || '', text));
  }

  function renderTelegram(t) {
    if (!t) return;
    const list = $('tg-status');
    list.replaceChildren();
    statusRow(list, 'Token', t.token_set ? 'saved' : 'not set yet', t.token_set ? 'good' : 'bad');
    statusRow(list, 'Your chat', t.paired ? 'paired (chat ' + t.chat_id + ')' : 'not paired yet', t.paired ? 'good' : 'bad');
    statusRow(list, 'Bot', t.running ? 'running in the background' : 'stopped', t.running ? 'good' : '');
    statusRow(list, 'Lock', t.locked ? 'locked: the bot ignores Telegram' : 'not locked', t.locked ? 'bad' : '');
    if (document.activeElement !== $('tg-proxy')) $('tg-proxy').value = t.proxy || '';

    const step = t.pairing ? t.pairing.step : 'idle';
    const pairing = step === 'starting' || step === 'waiting';
    $('tg-pair').disabled = !t.token_set || t.running || pairing;
    $('tg-pair').textContent = t.paired ? 'Pair again' : 'Pair';
    $('tg-pair-cancel').hidden = !pairing;
    $('tg-start').disabled = !t.token_set || !t.paired || t.running || pairing;
    $('tg-stop').disabled = !t.running;
    $('tg-lock').disabled = t.locked;
    $('tg-unlock').disabled = !t.locked;

    const box = $('tg-pairing');
    box.hidden = step === 'idle';
    $('tg-code').textContent = step === 'waiting' ? t.pairing.code : '';
    if (step === 'starting') $('tg-pairing-text').textContent = 'Reaching Telegram…';
    if (step === 'waiting') $('tg-pairing-text').textContent = 'In Telegram, open @' + t.pairing.bot + ' and send it this code within 5 minutes:';
    if (step === 'done') $('tg-pairing-text').textContent = 'Paired with chat ' + t.pairing.chat_id + '. Now start the bot.';
    if (step === 'failed') $('tg-pairing-text').textContent = 'Not paired: ' + t.pairing.error;
  }

  function telegramError(problem) {
    if (problem.status === 401) { $('dlg-telegram').close(); failed(problem); return; }
    const node = $('tg-error');
    node.textContent = problem.message;
    node.hidden = false;
  }

  // One Telegram action: run it, show the new status, show a problem in the panel.
  async function telegramDo(name, body, done) {
    $('tg-error').hidden = true;
    try {
      const answer = await api(name, body);
      if (answer.telegram) renderTelegram(answer.telegram);
      if (done) done(answer);
      refreshState();
    } catch (problem) { telegramError(problem); }
  }

  async function openTelegram() {
    $('tg-error').hidden = true;
    $('tg-token').value = '';
    $('dlg-telegram').showModal();
    renderTelegram(view.data && view.data.telegram);
    try {
      const fresh = await api('telegram');
      renderTelegram(fresh);
      if (fresh.pairing.step === 'starting' || fresh.pairing.step === 'waiting') watchPairing();
    } catch (problem) { telegramError(problem); }
  }

  function watchPairing() {
    clearInterval(pairTimer);
    pairTimer = setInterval(async () => {
      try {
        const answer = await api('pair-status');
        renderTelegram(answer.telegram);
        const step = answer.pairing.step;
        if (step !== 'starting' && step !== 'waiting') {
          clearInterval(pairTimer);
          pairTimer = 0;
          if (step === 'done') toast('Paired with your Telegram chat');
          refreshState();
        }
      } catch (problem) {
        clearInterval(pairTimer);
        pairTimer = 0;
        telegramError(problem);
      }
    }, 1500);
  }

  async function startPairing() {
    $('tg-error').hidden = true;
    try {
      const answer = await api('pair-start');
      const fresh = await api('telegram');
      renderTelegram(fresh);
      if (answer.pairing.step === 'starting' || answer.pairing.step === 'waiting') watchPairing();
    } catch (problem) { telegramError(problem); }
  }

  // ---- wiring ------------------------------------------------------------------------------------
  function wire() {
    buildKeypad();
    $('btn-new').addEventListener('click', openNew);
    $('btn-help').addEventListener('click', () => $('dlg-help').showModal());

    $('btn-mode').addEventListener('click', nextMode);
    $('btn-model').addEventListener('click', openModel);
    $('model-cancel').addEventListener('click', () => $('dlg-model').close());
    $('model-list').addEventListener('click', () => changeModel(''));
    $('form-model').addEventListener('submit', (event) => {
      event.preventDefault();
      const name = $('model-name').value.trim();
      if (!name) { $('model-error').textContent = 'Write a model name, or press “Show Claude\'s list”.'; $('model-error').hidden = false; return; }
      changeModel(name);
    });

    $('btn-rename').addEventListener('click', openRename);
    $('rename-cancel').addEventListener('click', () => $('dlg-rename').close());
    $('rename-auto').addEventListener('click', () => saveName(''));
    $('form-rename').addEventListener('submit', (event) => { event.preventDefault(); saveName($('rename-name').value); });
    $('btn-resume').addEventListener('click', () => resumeById(view.selected, $('btn-resume')));
    $('btn-move').addEventListener('click', openMove);
    $('move-cancel').addEventListener('click', () => $('dlg-move').close());
    $('form-move').addEventListener('submit', (event) => {
      event.preventDefault();
      moveSession();
    });
    $('btn-forget-ended').addEventListener('click', forgetAllClosed);

    $('btn-setup').addEventListener('click', openSetup);
    $('setup-close').addEventListener('click', () => $('dlg-setup').close());
    $('setup-again').addEventListener('click', runChecks);
    $('setup-rescan').addEventListener('click', rescanAccounts);
    $('setup-accounts').addEventListener('click', openAccounts);
    $('btn-accounts').addEventListener('click', openAccounts);
    $('acc-close').addEventListener('click', () => $('dlg-accounts').close());
    $('acc-refresh').addEventListener('click', loadAllAccounts);
    $('form-acc-add').addEventListener('submit', addAccount);
    $('acc-provider').addEventListener('change', renderAddForm);
    $('acc-name').addEventListener('input', renderAddForm);
    $('setup-stop').addEventListener('click', stopPage);

    $('btn-telegram').addEventListener('click', openTelegram);
    $('tg-close').addEventListener('click', () => $('dlg-telegram').close());
    $('tg-save').addEventListener('click', () => telegramDo('telegram-save', { token: $('tg-token').value, proxy: $('tg-proxy').value }, (answer) => {
      $('tg-token').value = '';
      if (!answer.changed.length) toast('Nothing changed');
      else toast('Saved' + (answer.restart_needed ? '. Stop and start the bot to use it.' : ''));
    }));
    $('tg-pair').addEventListener('click', startPairing);
    $('tg-pair-cancel').addEventListener('click', () => telegramDo('pair-cancel'));
    $('tg-start').addEventListener('click', () => telegramDo('telegram-start', {}, (answer) => toast(answer.started ? 'The bot is running' : 'The bot was running already')));
    $('tg-stop').addEventListener('click', () => telegramDo('telegram-stop', {}, (answer) => toast(answer.stopped ? 'The bot is stopped' : 'The bot was not running')));
    $('tg-lock').addEventListener('click', async () => {
      if (await confirmBox('Lock the bot? It ignores everything from Telegram until you unlock it here or with clb unlock.', 'Lock')) telegramDo('lock', {}, () => toast('The bot is locked'));
    });
    $('tg-unlock').addEventListener('click', () => telegramDo('unlock', {}, () => toast('The bot is unlocked')));

    $('btn-close-all').addEventListener('click', async () => {
      const running = view.data ? view.data.sessions.filter((s) => s.kind !== 'ended').length : 0;
      if (!(await confirmBox('Close all ' + running + ' sessions? Every Claude process started by clb on this Mac ends.', 'Close all'))) return;
      try {
        const done = await api('close-all');
        if (done.still_running.length) toast('Still running: ' + done.still_running.join(', ') + '. Check them in a terminal.', true);
        else toast('Closed ' + done.closed.length + (done.closed.length === 1 ? ' session' : ' sessions'));
      } catch (error) { failed(error); }
      refreshState();
    });

    $('btn-terminal').addEventListener('click', async () => {
      const id = view.selected;
      try {
        await api('attach', { id });
        toast('Opened ' + id + ' in a Terminal window. F12 there leaves it running.');
      } catch (error) { failed(error); }
    });

    $('history').addEventListener('change', () => {
      view.history = Number($('history').value) || 0;
      view.grown = 0;
      refreshScreen();
    });
    $('screen').addEventListener('keydown', keyboardKey);
    document.addEventListener('keydown', freeKey);
    for (const [id, key] of FOLDS) $(id).addEventListener('toggle', () => foldChanged(id, key));
    // The click that ends a drag does not choose the card it ends on.
    document.addEventListener('click', (event) => {
      if (Date.now() - swallowClick < 400) { event.stopPropagation(); event.preventDefault(); swallowClick = 0; }
    }, true);
    $('p-group').addEventListener('change', placeChanged);
    $('form-group').addEventListener('submit', saveGroup);
    $('group-cancel').addEventListener('click', () => $('dlg-group').close());
    $('group-drop').addEventListener('click', dropGroup);
    $('form-credit').addEventListener('submit', (event) => saveCredit(event, false));
    $('credit-cancel').addEventListener('click', () => $('dlg-credit').close());
    $('credit-off').addEventListener('click', () => saveCredit(null, true));
    $('btn-search').addEventListener('click', openSearch);
    $('search').addEventListener('input', () => { view.query = $('search').value; renderSessions(); });
    $('search').addEventListener('keydown', (event) => { if (event.key === 'Escape') { event.preventDefault(); closeSearch(); } });
    // An empty search box closes again when it is left.
    $('search').addEventListener('blur', () => { if (!$('search').value.trim()) closeSearch(); });
    $('btn-kbd').addEventListener('click', () => setKeyboard(!keyboardOn()));
    $('btn-settings').addEventListener('click', () => { renderKeyboard(); renderMax(true); $('dlg-settings').showModal(); });
    $('form-max').addEventListener('submit', saveMax);
    $('settings-close').addEventListener('click', () => $('dlg-settings').close());
    $('set-keyboard').addEventListener('change', () => setKeyboard($('set-keyboard').checked));
    $('screen').addEventListener('scroll', () => {
      const pre = $('screen');
      view.follow = pre.scrollHeight - pre.scrollTop - pre.clientHeight < 24;
      // At the top: load earlier lines, as long as the terminal has kept more.
      const kept = (view.screen && view.screen.id === view.selected && view.screen.history_size) || 0;
      if (pre.scrollTop === 0 && pre.scrollHeight > pre.clientHeight && view.history < kept && !view.grown) {
        view.history = Math.min(kept, view.history + 400);
        view.grown = view.history;
        // (If a look at the screen is under way, it asked for fewer lines: look again after it.)
        if (screenBusy) view.again = true; else refreshScreen();
      }
    });
    for (const [id, key, label] of [['fs-top', 'top', 'Start'], ['fs-up', 'pgup', 'Earlier'], ['fs-down', 'pgdn', 'Later'], ['fs-bottom', 'bottom', 'Latest']]) {
      $(id).addEventListener('click', () => pressKey(key, label));
    }
    $('suggestion').addEventListener('click', () => {
      const box = $('text');
      box.value = $('suggestion').dataset.text || '';
      box.focus();
      box.setSelectionRange(box.value.length, box.value.length);
      renderSuggestion();
    });
    $('btn-now').addEventListener('click', () => sendText(false, true));
    $('form-snippet').addEventListener('submit', saveSnippet);
    $('snippet-close').addEventListener('click', () => $('dlg-snippets').close());
    // A secret is typed as dots.
    $('snippet-secret').addEventListener('change', () => $('snippet-text').classList.toggle('masked', $('snippet-secret').checked));
    $('help-close').addEventListener('click', () => $('dlg-help').close());
    $('new-cancel').addEventListener('click', () => $('dlg-new').close());
    $('new-save').addEventListener('click', saveFolder);
    $('new-save-name').addEventListener('keydown', (event) => {
      // Enter in the name box saves the folder; it must not start the session.
      if (event.key === 'Enter') { event.preventDefault(); saveFolder(); }
    });
    $('form-new').addEventListener('submit', startNew);
    $('new-path').addEventListener('input', () => {
      clearTimeout(suggestTimer);
      suggestTimer = setTimeout(lookUpFolders, 180);
    });

    $('tab-screen').addEventListener('click', () => setTab('screen'));
    $('tab-result').addEventListener('click', () => setTab('result'));

    $('composer').addEventListener('submit', (event) => { event.preventDefault(); sendText(false); });
    $('text').addEventListener('input', () => askForHints(false));
    $('text').addEventListener('input', renderBlocks);
    $('text').addEventListener('paste', onPaste);
    $('btn-attach').addEventListener('click', () => $('attach-input').click());
    $('attach-input').addEventListener('change', () => {
      attachFiles([...$('attach-input').files]);
      $('attach-input').value = '';
    });
    // Files dropped anywhere on the page go into the message (and the browser does not open them
    // in place of the page).
    let dropTimer = 0;
    const withFiles = (event) => event.dataTransfer && [...event.dataTransfer.types].includes('Files');
    document.addEventListener('dragover', (event) => {
      if (!withFiles(event)) return;
      event.preventDefault();
      event.dataTransfer.dropEffect = view.selected ? 'copy' : 'none';
      $('composer').classList.add('dropping');
      clearTimeout(dropTimer);
      dropTimer = setTimeout(() => $('composer').classList.remove('dropping'), 250);
    });
    document.addEventListener('drop', (event) => {
      if (!withFiles(event)) return;
      event.preventDefault();
      $('composer').classList.remove('dropping');
      attachFiles([...event.dataTransfer.files]);
    });
    $('text').addEventListener('input', renderSuggestion);
    $('text').addEventListener('input', recallEdited);
    $('text').addEventListener('input', saveDraft);
    window.addEventListener('pagehide', saveDraft);
    $('text').addEventListener('blur', () => setTimeout(hideHints, 150));
    $('text').addEventListener('keydown', (event) => {
      if (!event.isComposing && hintKey(event)) { event.preventDefault(); return; }
      if (!event.isComposing && tabKey(event)) { event.preventDefault(); return; }
      if (!event.isComposing && recallKey(event)) { event.preventDefault(); return; }
      // Ctrl+Enter / ⌘+Enter: Claude's "send now", not queued behind the running step.
      if (event.key === 'Enter' && (event.ctrlKey || event.metaKey) && !event.isComposing) { event.preventDefault(); sendText(false, true); return; }
      if (event.key === 'Enter' && !event.shiftKey && !event.isComposing) {
        event.preventDefault();
        sendText(false);
      }
    });
    $('btn-force').addEventListener('click', async () => {
      if (await confirmBox('A dialog may be open in this session. Typing your text and pressing Enter could answer it. Send anyway?', 'Send anyway')) sendText(true);
    });

    $('btn-stop').addEventListener('click', async () => {
      const id = view.selected;
      try {
        const done = await api('cancel', { id });
        toast(done.stopped ? 'Stopped the running turn' : 'Nothing is running');
      } catch (error) { failed(error); }
      setTimeout(() => { refreshScreen(); refreshState(); }, 400);
    });

    $('btn-close').addEventListener('click', async () => {
      const s = current();
      if (!s) return;
      if (!(await confirmBox('Close ' + s.id + ' · ' + s.name + '? Its Claude process on this Mac ends.', 'Close it'))) return;
      try {
        const done = await api('close', { id: s.id });
        if (!done.gone) toast('The process could not be stopped. Check it in a terminal.', true);
        else toast(done.forced ? 'Closed (it did not leave by itself and was stopped)' : 'Closed');
      } catch (error) { failed(error); }
      refreshState();
    });

    $('btn-forget').addEventListener('click', () => forgetById(view.selected));

    $('btn-others').addEventListener('click', async () => {
      const list = $('others');
      $('btn-others').disabled = true;
      list.replaceChildren(make('li', '', 'Looking…'));
      try {
        const data = await api('others');
        list.replaceChildren();
        if (!data.others.length) list.append(make('li', '', 'None.'));
        for (const o of data.others) list.append(make('li', '', o.account + ' · ' + o.status + ' · ' + o.cwd));
      } catch (error) {
        list.replaceChildren();
        failed(error);
      } finally {
        $('btn-others').disabled = false;
      }
    });
  }

  // A new link opened in this same tab only changes the part after "#", which does not load the
  // page again. Take the new key and start over with it.
  window.addEventListener('hashchange', () => {
    const fresh = new URLSearchParams(location.hash.slice(1)).get('k');
    if (!fresh) return;
    try { sessionStorage.setItem('clb-key', fresh); } catch (e) { return; }
    history.replaceState(null, '', location.pathname);
    location.reload();
  });

  if (!key) {
    gate('');
    return;
  }
  wire();
  refreshState().then(() => {
    if (view.selected) select(view.selected);
    api('doctor').then((report) => {
      for (const login of report.logins) view.logins[login.name] = login.logged_in;
      if (view.data) renderAccounts();
    }).catch(() => { /* the Check panel shows any problem */ });
  });
  setInterval(refreshState, 2000);
  setInterval(refreshScreen, 1000);
  document.addEventListener('visibilitychange', () => {
    if (document.hidden) return;
    refreshState();
    refreshScreen();
    // Back from a login in Terminal and the browser: ask the accounts again.
    if ($('dlg-accounts').open) loadAllAccounts();
  });
})();
