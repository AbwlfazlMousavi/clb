// Drives clb's page in a headless Chrome with its own empty profile (the user's browsers are not
// touched) and reports what it sees. Usage: node browser-check.mjs <link> <work dir> <out dir>
import { spawn } from 'node:child_process';
import { writeFileSync, mkdirSync, appendFileSync } from 'node:fs';

const [link, workDir, outDir] = process.argv.slice(2);
const chromePath = '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const debugPort = 9333 + Math.floor(Math.random() * 500);
mkdirSync(outDir, { recursive: true });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const chrome = spawn(chromePath, [
  '--headless=new', `--remote-debugging-port=${debugPort}`, `--user-data-dir=${outDir}/profile`,
  '--no-first-run', '--no-default-browser-check', '--disable-extensions', '--window-size=1320,900', 'about:blank',
], { stdio: 'ignore' });

let failures = 0;
const check = (ok, what, detail) => {
  if (!ok) failures += 1;
  console.log(`${ok ? 'ok  ' : 'FAIL'} ${what}${detail !== undefined && !ok ? ' -> ' + JSON.stringify(detail) : ''}`);
};

try {
  let targets;
  for (let i = 0; i < 60; i += 1) {
    try { targets = await (await fetch(`http://127.0.0.1:${debugPort}/json`)).json(); break; } catch { await sleep(150); }
  }
  const ws = new WebSocket(targets.find((t) => t.type === 'page').webSocketDebuggerUrl);
  await new Promise((r) => { ws.onopen = r; });
  let nextId = 0;
  const waiting = new Map();
  const problems = [];
  ws.onmessage = (event) => {
    const msg = JSON.parse(event.data);
    if (msg.id && waiting.has(msg.id)) { waiting.get(msg.id)(msg); waiting.delete(msg.id); return; }
    if (msg.method === 'Runtime.exceptionThrown') problems.push('exception: ' + (msg.params.exceptionDetails.exception?.description || msg.params.exceptionDetails.text));
    if (msg.method === 'Runtime.consoleAPICalled' && msg.params.type === 'error') problems.push('console.error: ' + msg.params.args.map((a) => a.value ?? a.description).join(' '));
    if (msg.method === 'Log.entryAdded' && ['error', 'warning'].includes(msg.params.entry.level)) problems.push(`log ${msg.params.entry.level}: ${msg.params.entry.text} ${msg.params.entry.url || ''}`);
  };
  const send = (method, params = {}) => new Promise((resolve) => { nextId += 1; waiting.set(nextId, resolve); ws.send(JSON.stringify({ id: nextId, method, params })); });
  const js = async (expression) => {
    const r = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
    if (r.result.exceptionDetails) throw new Error('evaluate failed: ' + JSON.stringify(r.result.exceptionDetails));
    return r.result.result.value;
  };
  const until = async (expression, what, ms = 12000) => {
    const end = Date.now() + ms;
    while (Date.now() < end) { if (await js(expression)) { check(true, what); return true; } await sleep(150); }
    check(false, what, await js('document.body.innerText.slice(0, 600)'));
    return false;
  };
  const shot = async (name) => {
    const r = await send('Page.captureScreenshot', { format: 'png' });
    writeFileSync(`${outDir}/${name}.png`, Buffer.from(r.result.data, 'base64'));
  };
  const typeInto = (id, text) => js(`(() => { const e = document.getElementById(${JSON.stringify(id)}); e.value = ${JSON.stringify(text)}; e.dispatchEvent(new Event('input', {bubbles: true})); })()`);
  const enterIn = (id) => js(`document.getElementById(${JSON.stringify(id)}).dispatchEvent(new KeyboardEvent('keydown', {key: 'Enter', bubbles: true, cancelable: true}))`);
  const click = (selector) => js(`(() => { const e = document.querySelector(${JSON.stringify(selector)}); if (!e) return false; e.click(); return true; })()`);
  const sendPrompt = async (text) => { await typeInto('text', text); await enterIn('text'); };

  await send('Page.enable'); await send('Runtime.enable'); await send('Log.enable');
  await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'light' }] });

  // 1. Without the key the page shows only the instruction.
  await send('Page.navigate', { url: link.split('#')[0] });
  // (Until the page has loaded, the tab still shows about:blank, which has no #gate.)
  await until(`!!document.getElementById('gate') && !document.getElementById('gate').hidden && document.body.classList.contains('gated')`, 'without its link the page only says how to open it');
  await shot('0-no-key');

  // 2. The link opened in the same tab that showed the instruction (only the part after "#" changes).
  await send('Page.navigate', { url: link });
  await until(`document.querySelectorAll('.account').length === 2`, 'the accounts are shown');
  check(await js(`(() => { const main = document.querySelector('.account'); const rings = main.querySelectorAll('.ring'); const value = rings[0].querySelector('.ring-value'); return rings.length === 2 && value.getAttribute('stroke-dasharray') === '32.0 100' && rings[0].querySelector('.ring-number').textContent === '32' && rings[1].querySelector('.ring-value').classList.contains('mid') && rings[0].title.includes('resets in'); })()`), 'usage is drawn as two rings per account, with the number inside and the reset time as a tooltip');
  check(await js(`document.querySelectorAll('.account')[1].querySelectorAll('.ring.empty').length === 2 && document.querySelectorAll('.account')[1].querySelectorAll('.ring-when').length === 0`), 'an account without numbers has empty rings');
  check(await js(`[...document.querySelector('.account').querySelectorAll('.ring-label')].map(l => l.textContent).join('|').match(/^5h3[01]m\|7d3d 1[01]h$/) !== null`), 'under each ring: the limit, and in how long it starts afresh', await js(`[...document.querySelector('.account').querySelectorAll('.ring-label')].map(l => l.textContent).join('|')`));
  check(await js(`[...document.querySelectorAll('.account-name')].every(e => e.scrollWidth <= e.clientWidth + 1 && getComputedStyle(e).textOverflow !== 'ellipsis') && document.querySelectorAll('.account-name .dot').length === 2`), 'an account\'s name is shown whole, with the account\'s colour');
  await until(`(() => { const m = document.querySelector('#machines .machine'); return !!m && m.querySelector('b').textContent === 'Mac' && m.querySelectorAll('.bar-track').length === 3 && m.querySelectorAll('.bar-fill').length >= 2 && m.title.includes('CPU') && m.title.includes('RAM') && m.title.includes('GPU'); })()`, 'the top line shows how busy this Mac is: a bar each for CPU, memory and GPU');
  check(await js(`location.hash === '' && !location.href.includes('k=')`), 'the key is removed from the address bar', await js('location.href'));
  check(await js(`[...document.querySelectorAll('.account-name')].map(e => e.textContent).join(',')`) === 'main,second', 'accounts are in the config order');
  check(await js(`document.getElementById('conn').textContent.startsWith('connected')`), 'it says it is connected');
  await shot('1-empty');

  // Help.
  await click('#btn-help');
  await until(`document.getElementById('dlg-help').open && document.getElementById('dlg-help').innerText.includes('Answer a dialog')`, 'the Help button opens the guide');
  await shot('1b-help');
  await click('#help-close');
  check(await js(`!document.getElementById('dlg-help').open`), 'the guide closes');

  // Check and setup (clb doctor, clb accounts --check / --rescan).
  check(await js(`/^v\\d+\\.\\d+/.test(document.getElementById('version').textContent)`), 'the version is shown', await js(`document.getElementById('version').textContent`));
  await click('#btn-setup');
  await until(`document.getElementById('dlg-setup').open && document.querySelectorAll('#checks li').length >= 6 && document.getElementById('checks-summary').textContent === 'All good'`, 'the Check panel runs the same checks as clb doctor');
  check(await js(`[...document.querySelectorAll('#checks li')].some(li => li.textContent.includes('account second: logged in'))`), 'it says which accounts are logged in');
  await shot('1c-check');
  await click('#setup-rescan');
  await until(`document.getElementById('rescan-result').textContent === 'Added: claude7'`, 'an account logged in later is found and added');
  await until(`document.querySelectorAll('.account').length === 3 && [...document.querySelectorAll('.account-name')].map(e => e.textContent).join(',') === 'main,second,claude7'`, 'the new account is shown after the ones already there');
  await click('#setup-close');

  // Telegram (clb serve / stop / pair / lock / unlock).
  await click('#btn-telegram');
  await until(`document.getElementById('dlg-telegram').open && document.querySelectorAll('#tg-status dt').length === 4 && document.getElementById('tg-status').textContent.includes('not set yet')`, 'the Telegram panel shows where the bot stands');
  check(await js(`document.getElementById('tg-pair').disabled && document.getElementById('tg-start').disabled && document.getElementById('tg-stop').disabled`), 'nothing can be started before a token is saved');
  await typeInto('tg-token', 'not a token');
  await click('#tg-save');
  await until(`!document.getElementById('tg-error').hidden && document.getElementById('tg-error').textContent.includes('does not look like a bot token')`, 'a wrong token is refused with the reason');
  check(await js(`document.getElementById('tg-token').type === 'password'`), 'the token box hides what is typed');
  await click('#tg-lock');
  await until(`document.getElementById('dlg-confirm').open`, 'locking asks first');
  await click('#confirm-yes');
  await until(`document.getElementById('tg-status').textContent.includes('locked: the bot ignores Telegram') && document.getElementById('tg-lock').disabled`, 'the bot can be locked from the page');
  await shot('1d-telegram');
  await click('#tg-unlock');
  await until(`document.getElementById('tg-status').textContent.includes('not locked') && document.getElementById('tg-unlock').disabled`, 'and unlocked');
  await click('#tg-close');

  // 3. New session.
  await click('#btn-new');
  await until(`document.getElementById('dlg-new').open`, 'the new-session form opens');
  check(await js(`document.querySelector('#new-accounts input:checked') === null`), 'no account is chosen in advance');
  await click('#new-start');
  await until(`!document.getElementById('new-error').hidden`, 'starting without an account is refused in the form');
  await js(`document.querySelectorAll('#new-accounts input')[1].click()`);
  await typeInto('new-path', workDir + '/');
  await until(`document.querySelectorAll('#new-suggest button').length >= 1`, 'folders are suggested while typing');
  await shot('2-new-form');
  // Flags that switch the permission prompts off need a clear yes.
  await typeInto('new-path', workDir);
  await typeInto('new-flags', '--dangerously-skip-permissions');
  await click('#new-start');
  await until(`document.getElementById('dlg-confirm').open && document.getElementById('confirm-text').textContent.includes('without asking you first')`, 'a flag that switches off the permission prompts asks for a clear yes');
  await click('#confirm-no');
  await sleep(400);
  check(await js(`document.getElementById('dlg-new').open && document.querySelectorAll('.session').length === 0`), '"No" starts nothing');
  await typeInto('new-flags', '');
  check(await js(`document.getElementById('new-attach').type === 'checkbox' && !document.getElementById('new-attach').checked`), 'opening in a Terminal window is offered and off by default');
  check(await js(`[...document.getElementById('new-mode').options].map(o => o.value).join(',') === 'new,continue,pick' && document.getElementById('new-mode').value === 'new'`), 'a new, the most recent or a picked earlier conversation can be chosen');

  // Save the folder under a name.
  await typeInto('new-path', workDir);
  await typeInto('new-save-name', 'two words');
  await click('#new-save');
  await until(`!document.getElementById('new-error').hidden && document.getElementById('new-error').textContent.includes('cannot be a folder name')`, 'a name that is not one word is refused');
  await typeInto('new-save-name', 'demo');
  await click('#new-save');
  await until(`[...document.querySelectorAll('.saved-folder .use')].some(b => b.textContent === 'demo')`, 'the folder is saved and shown as a button');
  check(await js(`document.getElementById('new-path').value === 'demo' && document.getElementById('new-error').hidden`), 'the saved name is put in the folder box', await js(`document.getElementById('new-path').value`));
  await typeInto('new-path', '');
  await js(`[...document.querySelectorAll('.saved-folder .use')].find(b => b.textContent === 'demo').click()`);
  await until(`document.getElementById('new-path').value === 'demo' && [...document.querySelectorAll('#new-suggest button')].some(b => b.textContent.endsWith('/project-a/'))`, 'choosing a saved folder lists the folders inside it');
  await shot('2b-saved-folder');
  await click('#new-start');
  await until(`!document.getElementById('panel').hidden && document.getElementById('screen').textContent.includes('fake claude ready')`, 'the session starts and its screen is shown');
  check(await js(`document.getElementById('p-tag').textContent.includes('· demo · second')`), 'the session is listed under the saved name and its account', await js(`document.getElementById('p-tag').textContent`));

  // The real screen in a Terminal window (clb attach), earlier lines, and the rest of the keys.
  await click('#btn-terminal');
  await until(`!document.getElementById('toast').hidden && document.getElementById('toast').textContent.startsWith('Opened')`, 'Open in Terminal opens the real screen');
  check(await js(`document.getElementById('keypad-more').hidden`), 'the extra keys are tucked away');
  await click('#btn-more-keys');
  check(await js(`!document.getElementById('keypad-more').hidden && [...document.querySelectorAll('#keypad-more button')].map(b => b.textContent).join(' ') === '5 6 7 8 9 0 PgUp PgDn Start Latest Send now'`), 'More keys shows the rest of what clb key can press', await js(`[...document.querySelectorAll('#keypad-more button')].map(b => b.textContent).join(' ')`));
  await click('#btn-more-keys');
  await js(`(() => { const h = document.getElementById('history'); h.value = '200'; h.dispatchEvent(new Event('change', {bubbles: true})); })()`);
  await sleep(500);
  check(await js(`document.getElementById('history').value === '200' && document.getElementById('screen').textContent.includes('fake claude ready')`), 'earlier lines can be asked for');
  await js(`(() => { const h = document.getElementById('history'); h.value = '0'; h.dispatchEvent(new Event('change', {bubbles: true})); })()`);

  // 4. A prompt, typed like a person (Enter sends).
  await sendPrompt('hello from the browser سلام');
  await until(`document.getElementById('screen').textContent.includes('echo: hello from the browser سلام')`, 'a prompt is sent with Enter and its answer appears on the screen');
  check(await js(`document.getElementById('text').value === ''`), 'the box is emptied after sending');
  await shot('3-session');

  // Names: Claude's own by default, the user's after Rename.
  await until(`document.getElementById('p-tag').textContent.includes('hello from the browser') && document.getElementById('p-named').textContent.startsWith('Named by Claude')`, 'the session takes the name Claude gives it');
  await click('#btn-rename');
  await until(`document.getElementById('dlg-rename').open && document.getElementById('rename-name').value.startsWith('hello from the browser') && document.getElementById('rename-auto').hidden`, 'Rename starts from the current name');
  await typeInto('rename-name', 'browser name');
  await js(`document.getElementById('form-rename').requestSubmit()`);
  await until(`!document.getElementById('dlg-rename').open && document.getElementById('p-tag').textContent.includes('· browser name ·') && document.getElementById('p-named').textContent === 'Named by you.'`, 'the session can be given a name of the user\'s own');
  await until(`document.getElementById('screen').textContent.includes('Session renamed to: browser name')`, 'Claude itself is given the name too');

  // Model and mode.
  await until(`document.getElementById('p-model').textContent === 'Model: claude-opus-5-5' && document.getElementById('p-mode').textContent === 'Mode: auto mode'`, 'the model and the permission mode are shown');
  await click('#btn-mode');
  await until(`document.getElementById('p-mode').textContent === 'Mode: manual mode'`, 'Next mode goes to the next permission mode');
  await click('#btn-model');
  await until(`document.getElementById('dlg-model').open && document.getElementById('dlg-model').textContent.includes('default for new sessions of this account')`, 'Change model says what Claude saves');
  await js(`document.getElementById('form-model').requestSubmit()`);
  await until(`!document.getElementById('model-error').hidden`, 'an empty model name is not sent');
  await typeInto('model-name', 'sonnet');
  await js(`document.getElementById('form-model').requestSubmit()`);
  await until(`!document.getElementById('dlg-model').open && document.getElementById('p-model').textContent === 'Model: sonnet'`, 'the model can be changed');
  await shot('3b-named');

  // 5. Markup from a session stays text.
  await sendPrompt(`<img src=x onerror="document.title='hacked'"><b>bold</b>`);
  await until(`document.getElementById('screen').textContent.includes('<b>bold</b>')`, 'markup in a session is shown as text');
  await click('#tab-result');
  await until(`document.getElementById('result').textContent.includes('<b>bold</b>')`, 'the last result shows it as text too');
  // Where session text is shown there must be no elements made from it. (The page's own Help text
  // and its Model and Mode labels have bold words; those are not made from session text.)
  check(await js(`document.querySelectorAll('img, #screen *, #result :not(.result-text), #p-tag *, #p-banner *, #p-path *, .side .session b, .side .session a, .side .session i, #others *:not(li), #toast *, script[src]:not([src="/app.js"])').length === 0 && document.title === 'clb'`), 'nothing from a session became part of the page');
  await shot('4-result');
  await click('#tab-screen');

  // Files, pictures and long pastes in the message, as in Claude's own input box.
  const pasteText = (text) => js(`(() => { const box = document.getElementById('text'); box.focus(); box.setSelectionRange(box.value.length, box.value.length); const d = new DataTransfer(); d.setData('text/plain', ${JSON.stringify(text)}); box.dispatchEvent(new ClipboardEvent('paste', {clipboardData: d, bubbles: true, cancelable: true})); })()`);
  const PNG = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==';
  const dropFile = (name, type, base64, text, on = 'screen') => js(`(() => {
    const bytes = ${base64 ? `Uint8Array.from(atob(${JSON.stringify(base64)}), (c) => c.charCodeAt(0))` : `new TextEncoder().encode(${JSON.stringify(text || '')})`};
    const d = new DataTransfer();
    d.items.add(new File([bytes], ${JSON.stringify(name)}, { type: ${JSON.stringify(type)} }));
    const target = document.getElementById(${JSON.stringify(on)});
    target.dispatchEvent(new DragEvent('dragover', { dataTransfer: d, bubbles: true, cancelable: true }));
    const dropping = document.getElementById('composer').classList.contains('dropping');
    target.dispatchEvent(new DragEvent('drop', { dataTransfer: d, bubbles: true, cancelable: true }));
    return dropping;
  })()`);
  const boxValue = `document.getElementById('text').value`;
  await typeInto('text', 'see ');
  await pasteText('alpha\nbeta\ngamma\ndelta');
  check(await js(`${boxValue} === 'see [Pasted text #1 +3 lines]'`), 'a paste with three line breaks is folded, as in Claude', await js(boxValue));
  check(await js(`document.getElementById('toast').textContent === 'Paste it again to expand it'`), 'with Claude\'s hint: paste again to expand');
  check(await js(`(() => { const b = document.querySelector('#blocks .block.text'); return !!b && b.querySelector('.block-mark').textContent === '[Pasted text #1 +3 lines]' && b.querySelector('.block-about').textContent === 'alpha' && b.title === 'alpha\\nbeta\\ngamma\\ndelta' && b.querySelector('button').textContent === 'Expand'; })()`), 'under the box: the block, its first line, the whole text on hover, and Expand');
  await pasteText('alpha\nbeta\ngamma\ndelta');
  check(await js(`${boxValue} === 'see alpha\\nbeta\\ngamma\\ndelta' && document.getElementById('blocks').hidden`), 'pasting the same text again shows exactly what is in the block', await js(boxValue));
  await typeInto('text', 'one long line ');
  await pasteText('x'.repeat(801));
  check(await js(`${boxValue} === 'one long line [Pasted text #1]'`), 'one line longer than 800 characters is folded too', await js(boxValue));
  await pasteText('short\npaste');
  await sleep(100);
  check(await js(`${boxValue} === 'one long line [Pasted text #1]'`), 'a short paste is left to the browser (it goes in as it is)');
  await js(`document.querySelector('#blocks .block.text button').click()`);
  check(await js(`${boxValue} === 'one long line ' + 'x'.repeat(801)`), 'Expand under the box does the same as pasting again');

  await typeInto('text', 'see ');
  await pasteText('alpha\nbeta\ngamma\ndelta');
  check(await dropFile('shot one.png', 'image/png', PNG, '', 'screen'), 'files dragged over the page mark the message box as the place they go');
  await dropFile('notes.txt', 'text/plain', '', 'three notes', 'text');
  await dropFile('extra.txt', 'text/plain', '', 'more', 'text');
  check(await js(`${boxValue} === 'see [Pasted text #1 +3 lines][Image #2] [File #3 notes.txt] [File #4 extra.txt] '`), 'a dropped picture is [Image #N], any other file [File #N name], counted with the pastes', await js(boxValue));
  await until(`document.querySelectorAll('#blocks .block').length === 4 && !document.querySelector('#blocks .block.pending')`, 'each file goes to the Mac and is listed under the box');
  check(await js(`(() => { const img = document.querySelector('#blocks .block.image img'); return !!img && img.complete && img.naturalWidth === 1 && document.querySelector('#blocks .block.image .block-about').textContent === 'shot one.png · 70 B'; })()`), 'a picture shows a small view of itself, its name and size', await js(`document.querySelector('#blocks .block.image .block-about').textContent`));
  await js(`[...document.querySelectorAll('#blocks .block')].find((b) => b.textContent.includes('extra.txt')).querySelector('.block-out').click()`);
  check(await js(`${boxValue} === 'see [Pasted text #1 +3 lines][Image #2] [File #3 notes.txt] ' && document.querySelectorAll('#blocks .block').length === 3`), '× takes a file out of the message', await js(boxValue));
  await shot('4e-files');
  await enterIn('text');
  await until(`document.getElementById('screen').textContent.includes('delta[Image #1] ')`, 'sent: the paste unfolded and the picture attached by Claude ([Image #1])');
  // The result is read when its tab is opened: open it again until the turn's end is in.
  await until(`(document.getElementById('tab-result').click(), /^echo: see alpha\\nbeta\\ngamma\\ndelta\\[Image #1\\] \\/\\S+\\/files\\/[0-9a-f]{8}-notes\\.txt $/.test(document.getElementById('result').textContent))`, 'and the other file named by its path', 8000);
  await click('#tab-screen');
  check(await js(`${boxValue} === '' && document.getElementById('blocks').hidden`), 'the box and the list under it are empty after sending');
  await shot('4f-files-sent');

  // Claude's own hints while a /command or an @file is written.
  const hintValues = `[...document.querySelectorAll('#hints li:not(.hint-more) .hint-value')].map(e => e.textContent).join(',')`;
  await typeInto('text', '/');
  await until(`${hintValues} === '/clear,/compact,/mobile,/model,/morning' && !!document.querySelector('#hints .hint-more')`, 'a bare / shows what Claude shows first, and a row to read further');
  await js(`document.querySelector('#hints .hint-more').dispatchEvent(new MouseEvent('mousedown', {bubbles: true, cancelable: true}))`);
  await until(`${hintValues} === '/clear,/compact,/mobile,/model,/morning,/rename,/usage' && !document.querySelector('#hints .hint-more')`, 'More… reads further down Claude\'s list');
  await typeInto('text', '/mo');
  await until(`!document.getElementById('hints').hidden && ${hintValues} === '/mobile,/model,/morning'`, 'writing /mo shows the commands Claude suggests');
  check(await js(`document.querySelectorAll('#hints .hint-text')[1].textContent.startsWith('Switch model')`), 'each with its description');
  await shot('4b-hints');
  await js(`(() => { const t = document.getElementById('text'); for (const key of ['ArrowDown', 'ArrowDown', 'Tab']) t.dispatchEvent(new KeyboardEvent('keydown', {key, bubbles: true, cancelable: true})); })()`);
  check(await js(`document.getElementById('text').value === '/model ' && document.getElementById('hints').hidden`), '↓ ↓ Tab takes the marked one', await js(`document.getElementById('text').value`));
  await typeInto('text', 'look at @pro');
  await js(`(() => { const t = document.getElementById('text'); t.setSelectionRange(t.value.length, t.value.length); t.dispatchEvent(new Event('input', {bubbles: true})); })()`);
  await until(`${hintValues} === '@project-a/,@project-b/'`, 'writing @pro shows the files and folders Claude finds');
  await js(`document.querySelectorAll('#hints li')[1].dispatchEvent(new MouseEvent('mousedown', {bubbles: true, cancelable: true}))`);
  check(await js(`document.getElementById('text').value === 'look at @project-b/'`), 'a click takes that one, in place of the word', await js(`document.getElementById('text').value`));
  // In the middle of a text, as in Claude: a /command …
  const typeAt = (text, caret) => js(`(() => { const t = document.getElementById('text'); t.value = ${JSON.stringify(text)}; t.focus(); t.setSelectionRange(${caret}, ${caret}); t.dispatchEvent(new Event('input', {bubbles: true})); })()`);
  await typeAt('please run /mo', 14);
  await until(`${hintValues} === '/mobile,/model,/morning'`, 'a /command is suggested in the middle of a text too');
  await js(`document.querySelectorAll('#hints li')[1].dispatchEvent(new MouseEvent('mousedown', {bubbles: true, cancelable: true}))`);
  check(await js(`document.getElementById('text').value === 'please run /model '`), 'the chosen command goes into the text in place of the word', await js(`document.getElementById('text').value`));
  // … and a file while more text follows the caret: only that word is replaced, the caret stays behind it.
  await typeAt('fix @project please', 6);
  await until(`!document.getElementById('hints').hidden && document.querySelectorAll('#hints li:not(.hint-more)').length > 0`, 'a word in the middle of a text gets hints (the part up to the caret)');
  await js(`document.getElementById('text').dispatchEvent(new KeyboardEvent('keydown', {key: 'Escape', bubbles: true, cancelable: true}))`);
  check(await js(`document.getElementById('hints').hidden && document.getElementById('text').value === 'fix @project please'`), 'Esc hides the list and leaves the text as written');
  await typeAt('fix @pro please', 8);
  await until(`${hintValues} === '@project-a/,@project-b/'`, 'the files for the word at the caret');
  await js(`document.querySelectorAll('#hints li')[0].dispatchEvent(new MouseEvent('mousedown', {bubbles: true, cancelable: true}))`);
  check(await js(`(() => { const t = document.getElementById('text'); return t.value === 'fix @project-a/ please' && t.selectionStart === 15; })()`), 'the chosen folder replaces only that word; the rest of the text stays', await js(`document.getElementById('text').value`));
  // A file in the middle of a text: no second space where one already follows, and the caret goes behind it.
  await typeAt('open @project-a please', 15);
  await until(`${hintValues}.startsWith('@project-a/')`, 'the word before more text gets its hints');
  await js(`document.querySelectorAll('#hints li')[0].dispatchEvent(new MouseEvent('mousedown', {bubbles: true, cancelable: true}))`);
  check(await js(`document.getElementById('text').value === 'open @project-a/ please'`), 'no second space is added where one already follows', await js(`document.getElementById('text').value`));
  // Words that only contain the signs are not asked about.
  await typeAt('see src/main.rs and mail me@example.com', 39);
  await sleep(700);
  check(await js(`document.getElementById('hints').hidden`), 'a path or an e-mail address in the text shows no hints');
  await typeInto('text', '');
  await sleep(500);
  check(await js(`document.getElementById('hints').hidden`), 'an empty box shows no hints');

  // A question: Claude's choices as buttons, and the text box for an answer of one's own.
  await sendPrompt('ask');
  await until(`!document.getElementById('choices').hidden && [...document.querySelectorAll('#choices button')].map(b => b.textContent).join('|') === '1. Red|2. Blue|3. Type something.|4. Chat about this'`, 'a question shows its choices in Claude\'s own words');
  await until(`document.getElementById('btn-send').textContent === 'Answer' && document.getElementById('text').placeholder.includes('own answer')`, 'the text box is for an own answer while that question is open');
  await shot('4c-question');
  await sendPrompt('teal, in my own words');
  await until(`document.getElementById('p-status').textContent === 'idle' && [...document.querySelectorAll('.session-result')].some(e => e.textContent.includes('you answered: teal, in my own words'))`, 'the answer in one\'s own words reaches Claude');
  await until(`document.getElementById('choices').hidden && document.getElementById('btn-send').textContent === 'Send'`, 'afterwards the box is for prompts again');
  await sendPrompt('ask');
  await until(`document.querySelectorAll('#choices button').length === 4`, 'the question is asked again');
  await js(`[...document.querySelectorAll('#choices button')].find(b => b.textContent === '2. Blue').click()`);
  await until(`[...document.querySelectorAll('.session-result')].some(e => e.textContent.includes('you picked Blue'))`, 'a choice button picks that choice');

  // One of Claude's own lists, with choices that have no numbers (no hook reports those).
  await sendPrompt('pick');
  await until(`[...document.querySelectorAll('#choices button')].map(b => b.textContent).join('|') === 'Keep it|Change it'`, 'a list without numbers shows its choices as buttons');
  await sendPrompt('typed while the list is open');
  await until(`!document.getElementById('btn-force').hidden`, 'text is held back while one of Claude\'s own lists is open');
  await js(`document.getElementById('text').value = ''`);
  // Your own keyboard works on the screen like in a terminal ("Keyboard to the screen", on by default).
  const key = (target, name, shift) => js(`${target}.dispatchEvent(new KeyboardEvent('keydown', {key: ${JSON.stringify(name)}, shiftKey: ${!!shift}, bubbles: true, cancelable: true}))`);
  const marked = `(document.querySelector('#choices button.selected') || {}).textContent`;
  const toastIs = (text) => `!document.getElementById('toast').hidden && document.getElementById('toast').textContent === ${JSON.stringify(text)}`;
  check(await js(`document.getElementById('btn-kbd').getAttribute('aria-pressed') === 'true' && document.body.classList.contains('kbd-on')`), 'the keyboard goes to the screen by default');
  await until(`${marked} === 'Keep it'`, 'the list\'s cursor is on its first choice');
  await js(`document.activeElement && document.activeElement.blur()`);
  await key('document', 'ArrowDown');
  await until(`${marked} === 'Change it' && document.activeElement === document.getElementById('screen')`, '↓ moves the cursor in the session without clicking the screen first; the screen then has the keyboard');
  await key(`document.getElementById('screen')`, 'ArrowUp');
  await until(`${marked} === 'Keep it'`, '↑ moves it back');
  await key(`document.getElementById('screen')`, 'Tab');
  await until(toastIs('Pressed Tab'), 'Tab goes to the session (and does not leave the screen)');
  check(await js(`document.activeElement === document.getElementById('screen')`), 'the screen keeps the keyboard');
  await key(`document.getElementById('screen')`, 'Tab', true);
  await until(toastIs('Pressed ⇧Tab'), 'Shift+Tab too');
  await key(`document.getElementById('screen')`, ' ');
  await until(toastIs('Pressed Space'), 'and Space');
  // The same with real key presses (as the browser gets them from a keyboard), from nowhere in particular.
  const realKey = async (name, code, vk) => {
    for (const type of ['keyDown', 'keyUp']) await send('Input.dispatchKeyEvent', { type, key: name, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk });
  };
  await js(`document.activeElement && document.activeElement.blur()`);
  await typeInto('text', '');
  await js(`document.activeElement && document.activeElement.blur()`);
  await realKey('Tab', 'Tab', 9);
  await until(`${toastIs('Pressed Tab')} && document.activeElement === document.getElementById('screen')`, 'a real Tab goes to the session; the focus does not wander to a button');
  await realKey('ArrowDown', 'ArrowDown', 40);
  await until(`${marked} === 'Change it'`, 'a real ↓ moves the cursor in the session');
  await realKey('ArrowUp', 'ArrowUp', 38);
  await until(`${marked} === 'Keep it'`, 'a real ↑ moves it back');
  await realKey(' ', 'Space', 32);
  await until(toastIs('Pressed Space'), 'a real Space goes to the session');
  check(await js(`window.scrollY === 0 && document.getElementById('screen').scrollTop >= 0`), 'and the page does not scroll for it');
  // Not from a field: there the keys are for the text.
  await js(`document.getElementById('text').focus()`);
  await key(`document.getElementById('text')`, 'ArrowDown');
  await sleep(500);
  check(await js(`${marked} === 'Keep it'`), 'while you type in the text box, ↓ is not sent to the session');
  // Enter from nowhere answers nothing: it needs the screen.
  await js(`document.activeElement.blur()`);
  await key('document', 'Enter');
  await sleep(500);
  check(await js(`document.querySelectorAll('#choices button').length === 2`), 'Enter with nothing clicked does not answer the dialog');
  // Switched off, the keyboard is the page's again.
  await click('#btn-kbd');
  await until(`document.getElementById('btn-kbd').getAttribute('aria-pressed') === 'false' && !document.body.classList.contains('kbd-on')`, 'the switch above the screen turns it off');
  await js(`document.getElementById('screen').focus()`);
  await key(`document.getElementById('screen')`, 'ArrowDown');
  await sleep(600);
  check(await js(`${marked} === 'Keep it'`), 'switched off, ↓ is not sent');
  await click('#btn-settings');
  await until(`document.getElementById('dlg-settings').open && !document.getElementById('set-keyboard').checked`, 'Settings shows it as off');
  await click('#set-keyboard');
  await until(`document.getElementById('btn-kbd').getAttribute('aria-pressed') === 'true'`, 'and turns it on again');
  await click('#settings-close');
  await js(`document.getElementById('text').value = ''`);
  await js(`[...document.querySelectorAll('#choices button')].find(b => b.textContent === 'Change it').click()`);
  await until(`document.getElementById('screen').textContent.includes('you chose: Change it') && document.getElementById('choices').hidden`, 'pressing one moves the cursor to it and confirms');

  // A table in Claude's answer is drawn as a table.
  await sendPrompt('table');
  await until(`[...document.querySelectorAll('.session-result')].some(e => e.textContent.includes('Two fruits'))`, 'an answer with a table arrives');
  await click('#tab-result');
  await until(`!!document.querySelector('#result table.result-table')`, 'Last result draws the table as a table');
  check(await js(`[...document.querySelectorAll('#result th')].map(e => e.textContent).join('|') === 'Fruit|Colour' && document.querySelectorAll('#result tr').length === 3`), 'with its header and its rows');
  check(await js(`document.querySelector('#result td b').textContent === 'Red' && document.querySelector('#result td code').textContent === 'Purple' && document.querySelectorAll('#result th')[1].getAttribute('align') === 'center'`), 'bold, code and the alignment of a column are kept');
  check(await js(`[...document.querySelectorAll('#result .result-text')].map(e => e.textContent).join('~').includes('Two fruits:') && document.querySelector('#result').textContent.includes('That is all.')`), 'the text around the table stays text');
  await shot('4d-table');
  await click('#tab-screen');

  // Claude's suggested next prompt: shown above the text box; a click puts it there to change or send.
  await sendPrompt('suggest');
  await until(`!document.getElementById('suggestion').hidden && document.getElementById('suggestion').textContent === 'Claude suggests: run the tests'`, 'the suggested next prompt is shown above the text box');
  await click('#suggestion');
  check(await js(`document.getElementById('text').value === 'run the tests' && document.getElementById('suggestion').hidden`), 'a click puts it into the text box, where it can be changed', await js(`document.getElementById('text').value`));
  await typeInto('text', '');

  // While Claude works: "Send now" instead of waiting in the queue.
  await sendPrompt('slow');
  await until(`document.getElementById('p-status').textContent === 'busy' && !document.getElementById('btn-now').hidden`, 'while the session is busy there is a "Send now" button');
  await sendPrompt('wait for me');
  await until(`document.getElementById('screen').textContent.includes('Queued · ctrl+x ctrl+s to send now')`, 'a message sent with Enter is queued');
  await typeInto('text', 'hurry');
  await click('#btn-now');
  await until(`[...document.querySelectorAll('.session-result')].some(e => e.textContent.includes('echo: hurry')) && document.getElementById('screen').textContent.includes('echo: wait for me')`, '"Send now" makes Claude take it, and what was queued, right away');
  await until(`document.getElementById('btn-now').hidden`, 'the button goes away when the session is idle');

  // Everything the session printed can be read: scrolling to the top loads earlier lines.
  await sendPrompt('lines');
  await until(`[...document.querySelectorAll('.session-result')].some(e => e.textContent.includes('printed 120 lines')) && document.getElementById('screen').textContent.includes('line 120')`, 'more than a screen of output');
  check(await js(`!document.getElementById('screen').textContent.includes('line 1\\n') && document.getElementById('fs-scroll').hidden`), 'the screen shows its end');
  await js(`(() => { const p = document.getElementById('screen'); p.scrollTop = 0; p.dispatchEvent(new Event('scroll')); })()`);
  await until(`document.getElementById('screen').textContent.includes('line 1\\n')`, 'scrolling to the top brings the earlier lines');
  check(await js(`document.getElementById('screen').scrollTop > 0`), 'and the place in the screen is kept');
  await js(`(() => { const p = document.getElementById('screen'); p.scrollTop = p.scrollHeight; p.dispatchEvent(new Event('scroll')); })()`);

  // Snippets: saved once under a name; a click puts one into the text where the caret is.
  check(await js(`document.querySelectorAll('#snippets .snippet').length === 1 && document.getElementById('btn-snippets').textContent === '+'`), 'with no snippet saved there is only the chip that adds one');
  await click('#btn-snippets');
  await until(`document.getElementById('dlg-snippets').open`, 'the + chip opens the snippets');
  await click('#snippet-save');
  await until(`!document.getElementById('snippet-error').hidden`, 'a snippet without a name is refused');
  const saveSnippet = async (name, text, secret) => {
    await typeInto('snippet-name', name);
    await typeInto('snippet-text', text);
    if (secret) await js(`(() => { const box = document.getElementById('snippet-secret'); box.checked = true; box.dispatchEvent(new Event('change', {bubbles: true})); })()`);
    await click('#snippet-save');
    await until(`[...document.querySelectorAll('#snippet-list .name')].some(e => e.textContent === ${JSON.stringify(name)}) && document.getElementById('snippet-name').value === ''`, 'the snippet "' + name + '" is saved and listed');
  };
  await saveSnippet('greet', 'please say hi', false);
  check(await js(`!document.getElementById('snippet-text').classList.contains('masked')`), 'ordinary text is typed in the open');
  await js(`(() => { const box = document.getElementById('snippet-secret'); box.checked = true; box.dispatchEvent(new Event('change', {bubbles: true})); })()`);
  check(await js(`document.getElementById('snippet-text').classList.contains('masked')`), 'a secret is typed as dots');
  await saveSnippet('token', 'tok-12345-SECRET', true);
  check(await js(`[...document.querySelectorAll('#snippet-list .preview')].map(e => e.textContent).join('|') === 'please say hi|••••••' && !document.body.textContent.includes('tok-12345')`), 'the list shows the start of a text, and dots for a secret');
  await click('#snippet-close');
  await until(`[...document.querySelectorAll('#snippets .snippet')].map(e => e.textContent).join('|') === 'greet|token|+' && document.querySelector('#snippets .snippet.secret').textContent === 'token'`, 'each snippet is a chip above the text box; a secret one is marked');
  check(await js(`!document.querySelector('#snippets .snippet.secret').title.includes('tok-')`), 'a secret chip does not show its text');
  await typeAt('first  last', 6);
  await js(`[...document.querySelectorAll('#snippets .snippet')].find(e => e.textContent === 'greet').click()`);
  await until(`document.getElementById('text').value === 'first please say hi last'`, 'a click puts the snippet into the text where the caret is');
  check(await js(`document.getElementById('text').selectionStart === 19 && document.activeElement === document.getElementById('text')`), 'the caret is behind it, and writing can go on');
  await js(`(() => { const t = document.getElementById('text'); t.setSelectionRange(0, 5); })()`);
  await js(`[...document.querySelectorAll('#snippets .snippet')].find(e => e.textContent === 'token').click()`);
  await until(`document.getElementById('text').value === 'tok-12345-SECRET please say hi last'`, 'a snippet replaces what is selected; a secret arrives as its text');
  await typeInto('text', '');
  await click('#btn-snippets');
  await until(`document.getElementById('dlg-snippets').open && document.querySelectorAll('#snippet-list li').length === 2`, 'the snippets can be opened again');
  await js(`[...document.querySelectorAll('#snippet-list li')].find(li => li.querySelector('.name').textContent === 'token').querySelector('button.danger').click()`);
  await until(`document.querySelectorAll('#snippet-list li').length === 1`, 'a snippet can be removed');
  await click('#snippet-close');
  await until(`[...document.querySelectorAll('#snippets .snippet')].map(e => e.textContent).join('|') === 'greet|+'`, 'and its chip is gone');

  // The Fable models' own weekly limit: read from Claude's /usage screen with the small button.
  check(await js(`document.querySelectorAll('.account')[1].querySelectorAll('.ring').length === 2 && !!document.querySelectorAll('.account')[1].querySelector('.read-usage') && !document.querySelector('.account .read-usage') === false`), 'an account with a session has a button to read Claude\'s usage screen');
  check(await js(`(() => { const b = document.querySelectorAll('.account')[1].querySelector('.read-usage'); const r = b.getBoundingClientRect(); const card = document.querySelectorAll('.account')[1].getBoundingClientRect(); return Math.round(r.width) === 24 && Math.round(r.height) === 24 && r.bottom <= card.bottom && r.right <= card.right && getComputedStyle(b).fontSize === '0px'; })()`), 'that button is a small round one inside the card: its words are only a tooltip');
  await js(`document.querySelectorAll('.account')[1].querySelector('.read-usage').click()`);
  await until(`(() => { const rings = document.querySelectorAll('.account')[1].querySelectorAll('.ring'); return rings.length === 3 && rings[2].querySelector('.ring-label').firstChild.textContent === 'Fable' && rings[2].querySelector('.ring-when').textContent === 'Dec 5 1pm' && rings[2].querySelector('.ring-number').textContent === '97' && rings[2].querySelector('.ring-value').classList.contains('high') && rings[2].title.includes('Current week (Fable)'); })()`, 'the Fable limit appears as a third ring on that account');
  await until(`document.getElementById('screen').textContent.includes('(usage closed)')`, 'and the usage screen is closed again in the session');

  // Markup inside a table's cell stays text too (the table itself is built by the page).
  await sendPrompt('a table:\n| a | b |\n|---|---|\n| <img src=x onerror="document.title=\'hacked\'"> | **x** <i>y</i> |');
  await until(`[...document.querySelectorAll('.session-result')].some(e => e.textContent.includes('a table:'))`, 'the answer with that table arrives');
  await click('#tab-result');
  await until(`!!document.querySelector('#result table.result-table') && document.querySelector('#result').textContent.includes('a table:')`, 'a table that came from a session is drawn');
  check(await js(`document.querySelectorAll('#result img, #result i, #result script').length === 0 && document.querySelector('#result td').textContent.includes('<img src=x') && document.querySelectorAll('#result td')[1].textContent === 'x <i>y</i>' && document.title === 'clb'`), 'markup in its cells is shown as text', await js(`document.querySelector('#result').textContent`));
  await click('#tab-screen');

  // 6. A permission dialog.
  await sendPrompt('perm');
  await until(`!document.getElementById('p-banner').hidden && document.getElementById('p-banner').textContent.includes('A dialog is open')`, 'an open dialog is announced');
  await until(`document.getElementById('screen').textContent.includes('Do you want to proceed?')`, 'the dialog is on the screen');
  await until(`[...document.querySelectorAll('#choices button')].map(b => b.textContent).join('|') === '1. Yes|2. No' && document.getElementById('btn-send').textContent === 'Send'`, 'a permission prompt shows its choices, and has no place for an own answer');
  await sendPrompt('typed too early');
  await until(`!document.getElementById('btn-force').hidden`, 'text is held back while the dialog is open, with "Send anyway"');
  check(await js(`document.getElementById('text').value === 'typed too early'`), 'the held text stays in the box');
  await shot('5-dialog');
  // The keyboard itself: click the screen, then press 1.
  await js(`(() => { const s = document.getElementById('screen'); s.focus(); s.dispatchEvent(new KeyboardEvent('keydown', {key: '1', bubbles: true, cancelable: true})); })()`);
  await until(`document.getElementById('p-status').textContent === 'idle' && document.getElementById('screen').textContent.includes('ran: hi')`, 'with the screen clicked, the keyboard key 1 answers the dialog');
  await typeInto('text', '');

  // 7. Stop a running turn.
  await sendPrompt('slow');
  await until(`document.getElementById('p-status').textContent === 'busy' && !document.getElementById('btn-stop').disabled`, 'a running turn shows as busy');
  await click('#btn-stop');
  await until(`document.getElementById('p-status').textContent === 'idle'`, 'Stop turn stops it');

  // 8. Dark and narrow.
  await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'dark' }] });
  await sleep(300);
  await shot('6-dark');
  await send('Emulation.setDeviceMetricsOverride', { width: 400, height: 860, deviceScaleFactor: 2, mobile: true });
  await sleep(400);
  const widest = await js(`Math.max(...[...document.querySelectorAll('.panel:not([hidden]), .session, .account, .keypad, .composer, .screen, .panel-head')].map(e => Math.round(e.getBoundingClientRect().right)))`);
  check(widest <= 400 && await js(`document.documentElement.scrollWidth <= window.innerWidth + 1`), 'every part fits in a narrow window', widest);
  await shot('7-narrow');
  await send('Emulation.clearDeviceMetricsOverride');
  await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'light' }] });

  // Close all asks first.
  check(await js(`!document.getElementById('btn-close-all').hidden`), 'Close all is offered while sessions run');
  await click('#btn-close-all');
  await until(`document.getElementById('dlg-confirm').open && document.getElementById('confirm-text').textContent.includes('Close all 1 sessions')`, 'Close all asks first');
  await click('#confirm-no');
  await sleep(300);
  check(await js(`document.getElementById('p-status').textContent === 'idle'`), '"No" closes nothing');

  // A shell that keeps running after the turn is not "idle": Claude's own status line says so.
  await sendPrompt('bg');
  await until(`document.getElementById('p-status').textContent === 'waiting for shell response' && document.getElementById('p-status').classList.contains('shell')`, 'a session with a shell still running shows "waiting for shell response"');
  check(await js(`!!document.querySelector('.side .session .chip.shell') && document.querySelector('.side .session .chip.shell').title === 'waiting for shell response' && document.getElementById('btn-now').hidden`), 'in the list too, and it takes a prompt like an idle one');
  check(await js(`(() => { const meta = document.querySelector('.side .session .session-meta'); const tags = [...meta.querySelectorAll('.tag:not(.space)')].map(t => t.textContent); return tags.join('|') === 'second|sonnet' && meta.querySelector('.tag.space').textContent === 'demo' && !!meta.querySelector('.tag .dot.acc-1') && meta.querySelector('.age').textContent.endsWith(' ago'); })()`), 'a session\'s card shows its account, in the account\'s colour, and its model', await js(`document.querySelector('.side .session .session-meta').textContent`));
  check(await js(`(() => { const h = document.getElementById('hello'); return !!h.querySelector('svg.mix rect.shell') && h.querySelector('.tally.shell').textContent === '1' && h.getAttribute('aria-label').includes('1 waiting for a shell'); })()`), 'the top line draws the sessions as a bar of states with a count per state');
  await shot('8b-shell');

  // 9. Close, with a confirmation, then forget.
  await click('#btn-close');
  await until(`document.getElementById('dlg-confirm').open`, 'closing asks first');
  await click('#confirm-no');
  await sleep(300);
  check(await js(`document.getElementById('p-status').textContent === 'waiting for shell response'`), '"No" closes nothing');
  await click('#btn-close');
  await until(`document.getElementById('dlg-confirm').open`, 'closing asks again');
  await click('#confirm-yes');
  await until(`document.getElementById('p-status').textContent === 'ended' && !document.getElementById('btn-forget').hidden`, 'the session is closed and shown as ended');
  check(await js(`document.getElementById('live').hidden && !document.getElementById('result').hidden`), 'an ended session shows its last result and no keys');
  await shot('8-ended');

  // Closed sessions: their own place on the left, with Resume and Forget on each one.
  check(await js(`!document.getElementById('ended-box').hidden && !document.getElementById('ended-box').open && document.querySelector('#ended-box summary').textContent.startsWith('Closed sessions')`), 'closed sessions have their own place in the list, folded until it is opened');
  await js(`document.querySelector('#ended-box summary').click()`);
  await until(`document.getElementById('ended-box').open`, 'a click unfolds Closed sessions');
  check(await js(`[...document.querySelectorAll('#ended .closed-actions button')].map(b => b.textContent).join(',') === 'Resume,Forget' && document.querySelector('#ended .session[aria-current="true"]').parentElement.querySelector('.closed-actions')`), 'the chosen closed session has Resume and Forget right under it', await js(`[...document.querySelectorAll('#ended .closed-actions button')].map(b => b.textContent).join(',')`));
  check(await js(`document.querySelector('#ended .session-meta').textContent.includes('closed ')`), 'it says when it was closed');
  check(await js(`!document.getElementById('btn-resume').hidden`), 'the closed session itself offers Resume too');
  // Folded or unfolded, as it was left, also after the page is opened again.
  await js(`document.querySelector('#ended-box summary').click()`);
  await until(`!document.getElementById('ended-box').open`, 'Closed sessions can be folded');
  // Folded it stays, also while the list is looked at again every two seconds.
  let unfolded = false;
  for (let i = 0; i < 20; i += 1) { if (await js(`document.getElementById('ended-box').open`)) unfolded = true; await sleep(150); }
  check(!unfolded, 'once folded, Closed sessions does not unfold by itself');
  // (Opened again with no session chosen.)
  await js(`sessionStorage.removeItem('clb-selected')`);
  await send('Page.reload');
  await until(`document.querySelectorAll('.account').length > 0 && !document.getElementById('ended-box').hidden`, 'the page is opened again');
  await sleep(1500);
  check(await js(`!document.getElementById('ended-box').open`), 'Closed sessions stay folded after the page is opened again');
  await js(`document.querySelector('#ended-box summary').click()`);
  await until(`document.getElementById('ended-box').open`, 'and unfold again with a click');
  // Resume and Forget only under the closed session that is chosen.
  check(await js(`document.querySelectorAll('#ended .session').length === 1 && document.querySelectorAll('#ended .closed-actions').length === 0`), 'a closed session that is not chosen shows no Resume or Forget');
  await js(`document.querySelector('#ended .session').click()`);
  await until(`document.querySelectorAll('#ended .closed-actions').length === 1 && [...document.querySelectorAll('#ended .closed-actions button')].map(b => b.textContent).join(',') === 'Resume,Forget'`, 'a click on it shows them, right under it');
  await sleep(600);
  check(await js(`document.getElementById('ended-box').open`), 'it stays unfolded');
  await shot('8b-closed-list');
  // Resume from the list: the same conversation again, with its name.
  await js(`document.querySelector('#ended .closed-actions .primary').click()`);
  await until(`document.getElementById('p-status').textContent === 'idle' && document.getElementById('screen').textContent.includes('(resumed)')`, 'Resume opens the ended session again');
  check(await js(`document.getElementById('p-tag').textContent.includes('· browser name ·') && document.getElementById('btn-resume').hidden`), 'the resumed session has its name back', await js(`document.getElementById('p-tag').textContent`));
  await click('#btn-close');
  await until(`document.getElementById('dlg-confirm').open`, 'closing the resumed session asks');
  await click('#confirm-yes');
  await until(`document.getElementById('p-status').textContent === 'ended' && !document.getElementById('btn-forget').hidden`, 'and it can be closed again');
  // Forget all closed sessions asks first.
  await click('#btn-forget-ended');
  await until(`document.getElementById('dlg-confirm').open && document.getElementById('confirm-text').textContent.startsWith('Forget all 1 closed sessions?')`, 'forgetting all closed sessions asks first');
  await click('#confirm-no');
  await sleep(300);
  check(await js(`document.querySelectorAll('#ended .session').length === 1`), '"No" forgets nothing');
  await click('#btn-forget-ended');
  await until(`document.getElementById('dlg-confirm').open`, 'it asks again');
  await click('#confirm-yes');
  await until(`!document.getElementById('empty').hidden && document.querySelectorAll('.session').length === 0 && document.getElementById('ended-box').hidden`, 'Forget all empties the closed list');

  // Forgetting a saved name asks first.
  await click('#btn-new');
  await until(`document.getElementById('dlg-new').open && document.querySelectorAll('.saved-folder').length === 1`, 'the saved folder is offered again next time');
  await click('.saved-folder .forget');
  await until(`document.getElementById('dlg-confirm').open && document.getElementById('confirm-text').textContent.includes('itself is not touched')`, 'forgetting a name asks first');
  await click('#confirm-yes');
  await until(`document.querySelectorAll('.saved-folder').length === 0`, 'the name is forgotten');
  await click('#new-cancel');

  // Workspaces: the sessions of one folder belong together, and the list can shift between them.
  const startIn = async (folder) => {
    await click('#btn-new');
    await until(`document.getElementById('dlg-new').open`, 'the form opens for a session in ' + folder);
    await js(`document.querySelectorAll('#new-accounts input')[0].click()`);
    await typeInto('new-path', workDir + '/' + folder);
    await click('#new-start');
    await until(`!document.getElementById('dlg-new').open`, 'a session starts in ' + folder);
  };
  const spaces = `[...document.querySelectorAll('#workspaces .workspace')].map(b => b.textContent).join('|')`;
  const pick = (name) => js(`[...document.querySelectorAll('#workspaces .workspace')].find(b => b.textContent.startsWith(${JSON.stringify(name)})).click()`);
  await startIn('project-a');
  await until(`!document.getElementById('workspaces').hidden && ${spaces} === 'All1|project-a1' && document.querySelectorAll('#workspaces .ws-add').length === 1`, 'with sessions in one folder the switch shows it, with its +');
  await startIn('project-b');
  await until(`!document.getElementById('workspaces').hidden && ${spaces} === 'All2|project-a1|project-b1'`, 'sessions in two folders: a switch with one entry per folder');
  await pick('project-a');
  await until(`document.querySelectorAll('#sessions .session').length === 1 && document.getElementById('p-path').textContent.endsWith('project-a')`, 'choosing a workspace shows that folder\'s sessions only, and opens one');
  await shot('9-workspace');
  await click('#btn-new');
  await until(`document.getElementById('dlg-new').open && document.getElementById('new-path').value.endsWith('/project-a')`, 'New session starts from the chosen workspace\'s folder');
  await click('#new-cancel');
  await pick('project-b');
  await until(`document.querySelectorAll('#sessions .session').length === 1 && document.getElementById('p-path').textContent.endsWith('project-b')`, 'shifting to the other workspace shows its session');
  await pick('All');
  await until(`document.querySelectorAll('#sessions .session').length === 2 && document.querySelector('#workspaces .workspace[aria-selected="true"]').textContent === 'All2'`, '"All" shows every session again');
  await until(`[...document.querySelectorAll('#workspaces .workspace')].map(b => b.querySelectorAll('.dot').length).join(',') === '2,1,1' && document.querySelectorAll('#workspaces .dot.idle').length === 4`, 'each workspace is drawn with a dot per session, coloured by its state');
  // A colour per folder: the line on each card, the folder's name on it, and the workspace's entry.
  const lineOf = (card) => `getComputedStyle(${card}).getPropertyValue('--ws').trim()`;
  check(await js(`(() => { const cards = [...document.querySelectorAll('#sessions .session')]; const a = cards.find(c => c.textContent.includes('project-a')); const b = cards.find(c => c.textContent.includes('project-b')); const entry = (name) => [...document.querySelectorAll('#workspaces .workspace')].find(w => w.textContent.startsWith(name)); const colour = (e) => getComputedStyle(e).getPropertyValue('--ws').trim(); return !!colour(a) && !!colour(b) && colour(a) !== colour(b) && colour(a) === colour(entry('project-a')) && colour(b) === colour(entry('project-b')) && getComputedStyle(a).boxShadow.includes('inset'); })()`), 'sessions of different folders have different colour lines, the same as their workspace\'s entry');
  check(await js(`[...document.querySelectorAll('#sessions .session .tag.space')].map(t => t.textContent).sort().join('|') === 'project-a|project-b'`), 'with all sessions shown, each card names its folder in that colour');
  {
    // Under the pointer a card keeps its colour line, its border turns its workspace's colour, and
    // a glow of that colour shows behind it; it goes when the pointer leaves.
    const card = `[...document.querySelectorAll('#sessions .session')].find(c => c.textContent.includes('project-a'))`;
    const [x, y] = await js(`(() => { const r = ${card}.getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]; })()`);
    const look = `(() => { const c = ${card}; const s = getComputedStyle(c); const probe = document.createElement('i'); probe.style.color = s.getPropertyValue('--ws').trim(); document.body.append(probe); const ws = getComputedStyle(probe).color; probe.remove(); return { ws, border: s.borderTopColor, shadow: s.boxShadow }; })()`;
    await send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y, buttons: 0 });
    await sleep(250);
    const hovered = await js(look);
    check(hovered.border === hovered.ws && hovered.shadow.includes('inset') && hovered.shadow.includes('14px'), 'under the pointer a card keeps its colour line and gets its workspace\'s border and glow', hovered);
    await shot('9b-hover');
    await send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 2, y: 2, buttons: 0 });
    await sleep(250);
    const left = await js(look);
    check(left.shadow.includes('inset') && !left.shadow.includes('14px'), 'the glow is there only under the pointer', left);
  }
  await pick('project-a');
  await until(`document.querySelectorAll('#sessions .session').length === 1 && document.querySelectorAll('#sessions .session .tag.space').length === 0`, 'with one workspace chosen the line is enough: the folder\'s name is not repeated');
  await pick('All');
  await until(`document.querySelectorAll('#sessions .session').length === 2`, 'all sessions again');

  // Search: a button in the top line that opens a box; what is typed narrows the list.
  check(await js(`document.getElementById('search').hidden && !document.getElementById('btn-search').hidden`), 'the search box is closed until it is asked for');
  await click('#btn-search');
  await until(`!document.getElementById('search').hidden && document.activeElement === document.getElementById('search') && document.getElementById('btn-search').hidden`, 'a click on Search opens the box, ready to type');
  await typeInto('search', 'project-b');
  await until(`document.querySelectorAll('#sessions .session').length === 1 && document.querySelector('#sessions .session').textContent.includes('project-b')`, 'typing a folder\'s name leaves its sessions');
  await typeInto('search', 'main idle');
  await until(`document.querySelectorAll('#sessions .session').length === 2`, 'an account and a state: every word must match');
  await typeInto('search', 'nothing-like-this');
  await until(`document.querySelectorAll('#sessions .session').length === 0 && !document.getElementById('no-sessions').hidden && document.getElementById('no-sessions').textContent === 'No match.'`, 'nothing matches: the list says so');
  await js(`document.getElementById('search').dispatchEvent(new KeyboardEvent('keydown', {key: 'Escape', bubbles: true, cancelable: true}))`);
  await until(`document.getElementById('search').hidden && document.getElementById('search').value === '' && document.querySelectorAll('#sessions .session').length === 2`, 'Esc clears the search and closes the box');

  // A workspace's +: a new session in its folder; only the account and a name are asked.
  await js(`[...document.querySelectorAll('#workspaces .ws-entry')].find(e => e.textContent.startsWith('project-b')).querySelector('.ws-add').click()`);
  await until(`document.getElementById('dlg-new').open && document.getElementById('dlg-new').classList.contains('in-space')`, 'a workspace\'s + opens the short form');
  check(await js(`document.getElementById('new-title').textContent === 'New session in project-b' && document.getElementById('new-where').textContent.endsWith('project-b') && getComputedStyle(document.getElementById('new-path')).display === 'none' && getComputedStyle(document.getElementById('new-flags')).display === 'none' && getComputedStyle(document.getElementById('new-name')).display !== 'none' && document.activeElement === document.getElementById('new-name')`), 'it asks only for the account and a name; the folder is shown, not asked');
  await shot('9b-workspace-new');
  await typeInto('new-name', 'from the plus');
  await click('#new-start');
  await until(`!document.getElementById('new-error').hidden && document.getElementById('dlg-new').open`, 'an account is still required');
  await js(`document.querySelectorAll('#new-accounts input')[0].click()`);
  await click('#new-start');
  await until(`!document.getElementById('dlg-new').open && document.getElementById('p-tag').textContent.includes('from the plus') && document.getElementById('p-path').textContent.endsWith('project-b')`, 'the new session runs in that workspace\'s folder, with its name');
  await until(`${spaces} === 'All3|project-a1|project-b2'`, 'and the workspace counts it');
  // The ordinary New session is the full form again.
  await click('#btn-new');
  await until(`document.getElementById('dlg-new').open && !document.getElementById('dlg-new').classList.contains('in-space') && document.getElementById('new-title').textContent === 'New session' && getComputedStyle(document.getElementById('new-path')).display !== 'none'`, 'New session in the top line asks for everything');
  await click('#new-cancel');

  // A dot of each state sits on the same line as the others (an error's dot too).
  check(await js(`(() => { const box = document.querySelector('#workspaces .workspace .dots'); const one = (state) => { const d = document.createElement('span'); d.className = 'dot ' + state; box.append(d); return d; }; const idle = one('idle'); const bad = one('error'); const busy = one('working'); const tops = [idle, bad, busy].map(d => Math.round(d.getBoundingClientRect().top)); const ok = tops[0] === tops[1] && tops[1] === tops[2] && getComputedStyle(bad).marginTop === '0px'; [idle, bad, busy].forEach(d => d.remove()); return ok; })()`), 'an error\'s dot is in line with the other dots');

  // The session's terminal is sized to the screen box, so that Claude's screen fills it.
  await until(`(() => { const [c, r] = (document.getElementById('screen').dataset.size || '').split('x').map(Number); return c > 100 && r >= 10; })()`, 'the session\'s terminal is given the size of the screen box');
  check(await js(`(() => { const pre = document.getElementById('screen'); const [c, r] = pre.dataset.size.split('x').map(Number); const style = getComputedStyle(pre); const pen = document.createElement('canvas').getContext('2d'); pen.font = style.font; const char = pen.measureText('M'.repeat(100)).width / 100; const across = pre.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight); const down = pre.clientHeight - parseFloat(style.paddingTop) - parseFloat(style.paddingBottom); return c * char <= across && across - c * char < 2 * char + 1 && r >= Math.floor(down / parseFloat(style.lineHeight)); })()`), 'it fills the box: as many columns as fit, and at least as many rows', await js(`document.getElementById('screen').dataset.size`));

  // ↑ and ↓ in the message box: what was sent to this session before, newest first, as in a terminal.
  await sendPrompt('first prompt');
  await until(`document.getElementById('screen').textContent.includes('echo: first prompt')`, 'a first prompt is answered');
  await sendPrompt('second prompt');
  await until(`document.getElementById('screen').textContent.includes('echo: second prompt')`, 'a second one too');
  const arrow = (key) => js(`(() => { const box = document.getElementById('text'); box.focus(); return box.dispatchEvent(new KeyboardEvent('keydown', {key: '${key}', bubbles: true, cancelable: true})); })()`);
  await typeInto('text', 'half writ');
  await js(`document.getElementById('text').setSelectionRange(0, 0)`);
  await arrow('ArrowUp');
  await until(`document.getElementById('text').value === 'second prompt'`, '↑ brings back the last prompt sent');
  await arrow('ArrowUp');
  await until(`document.getElementById('text').value === 'first prompt'`, '↑ again, the one before it');
  await arrow('ArrowUp');
  await sleep(300);
  check(await js(`document.getElementById('text').value === 'first prompt'`), 'there is nothing older: it stays');
  await arrow('ArrowDown');
  await until(`document.getElementById('text').value === 'second prompt'`, '↓ goes forward again');
  await arrow('ArrowDown');
  await until(`document.getElementById('text').value === 'half writ'`, 'and past the newest, back to what was being written');
  await typeInto('text', '');

  // The order of the running sessions: dragged with the mouse, and kept.
  const order = `[...document.querySelectorAll('#sessions > li')].map(li => li.dataset.id).join(',')`;
  const before = (await js(order)).split(',');
  check(before.length === 3 && before.every(Boolean), 'three running sessions, each with its id', before);
  const centre = (selector) => js(`(() => { const r = document.querySelector(${JSON.stringify(selector)}).getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2, r.top, r.height]; })()`);
  const mouse = (type, x, y) => send('Input.dispatchMouseEvent', { type, x, y, button: 'left', buttons: type === 'mouseReleased' ? 0 : 1, clickCount: 1 });
  const lastCard = `#sessions > li[data-id="${before[2]}"] .session`;
  {
    const [x, , top] = await centre(`#sessions > li[data-id="${before[0]}"] .session`);
    const [lx, ly] = await centre(lastCard);
    // Halfway: the card waits faded where it would go, and a copy follows the pointer.
    await mouse('mousePressed', lx, ly);
    for (let i = 1; i <= 10; i += 1) { await mouse('mouseMoved', lx, ly + (top + 4 - ly) * i / 10); await sleep(16); }
    await sleep(150);
    check(await js(`!!document.querySelector('.drag-ghost') && document.querySelector('#sessions > li.dragging').dataset.id === ${JSON.stringify(before[2])} && document.querySelector('#sessions > li').dataset.id === ${JSON.stringify(before[2])}`), 'while it is dragged, a copy follows the pointer and the card waits where it would go');
    await shot('9e-dragging');
    await mouse('mouseReleased', x, top + 4);
    await sleep(500);
  }
  const wanted = [before[2], before[0], before[1]].join(',');
  await until(`${order} === ${JSON.stringify(wanted)} && !document.querySelector('.drag-ghost')`, 'dropped at the top, the last session is first');
  check(await js(`document.getElementById('p-tag').textContent.includes('from the plus')`), 'the drag did not choose another session');
  await sleep(2500);
  check(await js(order) === wanted, 'the order is kept when the list is looked at again', await js(order));
  await send('Page.reload');
  await until(`document.querySelectorAll('#sessions > li').length === 3 && ${order} === ${JSON.stringify(wanted)}`, 'and after the page is opened again');
  // Alt+↓ on a card moves it one place down.
  await js(`(() => { const card = document.querySelector('#sessions > li .session'); card.focus(); card.dispatchEvent(new KeyboardEvent('keydown', {key: 'ArrowDown', altKey: true, bubbles: true, cancelable: true})); })()`);
  await until(`${order} === ${JSON.stringify([before[0], before[2], before[1]].join(','))}`, 'Alt+↓ on a card moves it one place down');

  // Groups of your own: a workspace that is not a folder; a session dragged onto it is in it only.
  check(await js(`!!document.querySelector('#workspaces .ws-new')`), 'the workspaces offer a new group');
  await click('#workspaces .ws-new');
  await until(`document.getElementById('dlg-group').open && document.getElementById('group-drop').hidden && document.activeElement === document.getElementById('group-name')`, '+ Group asks for a name');
  await typeInto('group-name', 'all');
  await click('#group-save');
  await until(`!document.getElementById('group-error').hidden && document.getElementById('group-error').textContent.includes('All')`, '"All" is not a name a group can have');
  await typeInto('group-name', 'Review');
  await click('#group-save');
  await until(`!document.getElementById('dlg-group').open && ${spaces} === 'All3|Review0|project-a1|project-b2' && !!document.querySelector('#workspaces .workspace.group')`, 'the new group is shown first, empty');
  {
    const projectA = await js(`[...document.querySelectorAll('#sessions > li')].find(li => li.textContent.includes('project-a')).dataset.id`);
    const [gx, gy] = await centre('#workspaces .workspace.group');
    const [ax, ay] = await centre(`#sessions > li[data-id="${projectA}"] .session`);
    await mouse('mousePressed', ax, ay);
    for (let i = 1; i <= 12; i += 1) { await mouse('mouseMoved', ax + (gx - ax) * i / 12, ay + (gy - ay) * i / 12); await sleep(16); }
    await sleep(150);
    check(await js(`document.querySelector('#workspaces .workspace.group').classList.contains('drop-here')`), 'a group under the dragged card is outlined');
    await shot('9f-drop-on-group');
    await mouse('mouseReleased', gx, gy);
    await until(`${spaces} === 'All3|Review1|project-b2'`, 'dropped onto the group, the session is in it, and not in its folder\'s workspace any more');
    await sleep(500);
    await pick('Review');
    await until(`document.querySelectorAll('#sessions .session').length === 1 && document.querySelector('#sessions > li').dataset.id === ${JSON.stringify(projectA)} && document.getElementById('p-path').textContent.endsWith('project-a')`, 'the group shows its session');
    check(await js(`[...document.querySelectorAll('#sessions .session .tag')].some(t => t.textContent === 'project-a' && !t.classList.contains('space'))`), 'in a group each card names its folder');
    check(await js(`document.getElementById('p-group').selectedOptions[0].textContent === 'Review' && [...document.getElementById('p-group').options].map(o => o.textContent).join('|') === 'project-a (its folder)|Review|New group…'`), 'the panel says which workspace it is in, and offers the others', await js(`[...document.getElementById('p-group').options].map(o => o.textContent).join('|')`));
    await shot('9g-group');
    // Through the panel, back to its folder.
    await js(`(() => { const s = document.getElementById('p-group'); s.value = ''; s.dispatchEvent(new Event('change', {bubbles: true})); })()`);
    await until(`${spaces} === 'All3|Review0|project-a1|project-b2'`, 'the panel takes it out of the group again');
    await until(`document.querySelectorAll('#sessions .session').length === 0 && document.getElementById('no-sessions').textContent.includes('drag a session onto Review')`, 'an empty group says how to fill it');
    await pick('All');
    // Through the panel, into the group.
    await js(`[...document.querySelectorAll('#sessions > li')].find(li => li.dataset.id === ${JSON.stringify(projectA)}).querySelector('.session').click()`);
    await until(`document.getElementById('p-path').textContent.endsWith('project-a')`, 'the session is chosen again');
    const reviewKey = await js(`document.querySelector('#workspaces .workspace.group').dataset.key`);
    await js(`(() => { const s = document.getElementById('p-group'); s.value = ${JSON.stringify(reviewKey)}; s.dispatchEvent(new Event('change', {bubbles: true})); })()`);
    await until(`${spaces} === 'All3|Review1|project-b2'`, 'and the panel puts it into the group');
  }
  // ✎: rename the group, or remove it (its sessions go back to their folders; none is closed).
  await click('#workspaces .ws-edit');
  await until(`document.getElementById('dlg-group').open && document.getElementById('group-name').value === 'Review' && !document.getElementById('group-drop').hidden`, '✎ opens the group to rename or remove it');
  await typeInto('group-name', 'Checks');
  await click('#group-save');
  await until(`${spaces} === 'All3|Checks1|project-b2'`, 'the group is renamed');
  await click('#workspaces .ws-edit');
  await until(`document.getElementById('dlg-group').open`, 'opened again');
  await click('#group-drop');
  await until(`document.getElementById('dlg-confirm').open && document.getElementById('confirm-text').textContent.includes('back in its folder\\'s workspace; it is not closed')`, 'removing a group asks first, and says its session is not closed');
  await click('#confirm-yes');
  await until(`!document.getElementById('dlg-group').open && ${spaces} === 'All3|project-a1|project-b2' && document.querySelectorAll('#sessions .session').length === 3`, 'the group is removed and its session is back in its folder');

  // All accounts (clb accounts --all, add, login, show, hide).
  const rowOf = (name) => `[...document.querySelectorAll('#acc-list .acc-row')].find(r => r.querySelector('.acc-name').textContent === '${name}')`;
  await click('#btn-accounts');
  await until(`document.getElementById('dlg-accounts').open && document.querySelectorAll('#acc-list .acc-row').length === 4`, 'All accounts lists every account on the Mac');
  check(await js(`[...document.querySelectorAll('#acc-list .acc-name')].map(e => e.textContent).join(',')`) === 'main,second,claude7,claude9', 'the config\'s first, in its order, then the one clb does not have', await js(`[...document.querySelectorAll('#acc-list .acc-name')].map(e => e.textContent).join(',')`));
  check(await js(`[...document.querySelectorAll('#acc-list .switch input')].map(i => i.checked).join(',') === 'true,true,true,false' && ${rowOf('claude9')}.classList.contains('off')`), 'each has a switch: on for the shown ones');
  check(await js(`${rowOf('claude9')}.querySelector('.badge').textContent === 'not logged in' && ${rowOf('claude9')}.querySelector('.acc-end button').textContent === 'Log in' && !${rowOf('claude7')}.querySelector('.acc-end button')`), 'one that is not logged in says so and offers to log in');
  check(await js(`${rowOf('main')}.querySelector('code').textContent === 'claude' && ${rowOf('claude9')}.querySelector('.acc-folder').textContent === '~/.claude-account-9'`), 'with its command and its folder');
  check(await js(`document.getElementById('acc-name').placeholder === 'claude2' && document.getElementById('acc-dir').placeholder === '~/.claude-account-2' && document.getElementById('acc-command-text').textContent === 'Add the command claude2 to ~/.zshrc'`), 'the add form suggests the next free name, its folder and its command', await js(`document.getElementById('acc-command-text').textContent`));
  check(await js(`(() => { const s = ${rowOf('main')}.querySelector('.switch input'); const r = s.getBoundingClientRect(); return getComputedStyle(s).appearance === 'none' && Math.round(r.width) === 38 && Math.round(r.height) === 22; })()`), 'the switch is drawn as a switch');
  await shot('9c-accounts');
  await js(`${rowOf('second')}.querySelector('.switch input').click()`);
  await until(`[...document.querySelectorAll('.account-name')].map(e => e.textContent).join(',') === 'main,claude7' && ${rowOf('second')}.classList.contains('off')`, 'switching an account off takes its card away');
  await js(`${rowOf('second')}.querySelector('.switch input').click()`);
  await until(`[...document.querySelectorAll('.account-name')].map(e => e.textContent).join(',') === 'main,second,claude7'`, 'and on again brings it back in its place');
  await js(`${rowOf('claude9')}.querySelector('.switch input').click()`);
  await until(`[...document.querySelectorAll('.account-name')].map(e => e.textContent).join(',') === 'main,second,claude7,claude9' && !!document.querySelector('.account.signed-out')`, 'showing an account clb did not have gives it a card (not logged in yet)');
  await click(`#acc-list .acc-row:last-child .acc-end button`);
  await until(`!document.getElementById('toast').hidden && document.getElementById('toast').textContent.includes('Terminal window')`, 'Log in opens Claude\'s login in a Terminal window');
  await typeInto('acc-name', 'demo');
  check(await js(`document.getElementById('acc-dir').placeholder === '~/.claude-account-demo' && document.getElementById('acc-command-text').textContent.includes('demo')`), 'a name of one\'s own changes the folder and the command it gets');
  await click('#acc-add');
  await until(`!document.getElementById('acc-done').hidden && document.querySelectorAll('#acc-list .acc-row').length === 5 && [...document.querySelectorAll('.account-name')].some(e => e.textContent === 'demo')`, 'a new account is added: a row, a card, and a note on what comes next');
  check(await js(`document.getElementById('acc-done').textContent.includes('~/.claude-account-demo') && document.getElementById('acc-done').textContent.includes('The command demo is in ~/.zshrc')`), 'the note names its folder and its command', await js(`document.getElementById('acc-done').textContent`));
  await typeInto('acc-name', 'demo');
  await click('#acc-add');
  await until(`!document.getElementById('acc-error').hidden && document.getElementById('acc-error').textContent.includes('already')`, 'a name that is taken is refused in the form');
  await shot('9d-accounts-added');
  await click('#acc-close');

  // An API account (it pays per use, run headless): what it spent and the credit left, not limits.
  appendFileSync(process.env.CLB_HOME + '/config.toml', '\n[[accounts]]\nname = "api"\nconfig_dir = "/fake/.claude-account-api"\nusage_key = "claude-account-api"\nheadless = true\n');
  const apiCard = `[...document.querySelectorAll('.account')].find(c => c.querySelector('.account-name').textContent === 'api')`;
  await until(`!!${apiCard} && !!${apiCard}.querySelector('.spent') && ${apiCard}.querySelector('.spent-usd').textContent === '$0.00' && ![...${apiCard}.querySelectorAll('.ring-label')].some(l => l.textContent.startsWith('5h'))`, 'an API account\'s card shows what it spent instead of the 5h and 7d rings');
  check(await js(`${apiCard}.querySelector('.ring.empty') !== null && !!${apiCard}.querySelector('button.read-usage') && !!${apiCard}.querySelector('button.set-credit')`), 'its credit is not known until it is said, and it has ⟳ and $');
  await click(`.account:last-child button.set-credit`);
  await until(`document.getElementById('dlg-credit').open && document.getElementById('credit-off').hidden`, '$ asks what the Console shows left');
  await typeInto('credit-usd', '5');
  await click('#credit-save');
  await until(`!document.getElementById('dlg-credit').open && document.getElementById('toast').textContent.includes('$5.00 left')`, 'the credit is taken');
  await until(`${apiCard}.querySelector('.ring:not(.empty) .ring-when') && ${apiCard}.querySelector('.ring .ring-when').textContent === '$5.00'`, 'the card shows the credit left under its ring');
  await click(`.account:last-child button.read-usage`);
  await until(`document.getElementById('toast').textContent.startsWith('api: $0.00 spent · $5.00 of $5.00 left')`, '⟳ counts again what it spent');
  await shot('9f-api-account');

  // Move a session to another account (clb move); Claude's question about it is answered here.
  await click('#btn-new');
  await until(`document.getElementById('dlg-new').open`, 'a new session, to move it later');
  await js(`[...document.querySelectorAll('#new-accounts input')].find(i => i.value === 'claude7').click()`);
  await typeInto('new-path', workDir);
  await typeInto('new-name', 'to move');
  await click('#new-start');
  await until(`document.getElementById('p-status').textContent === 'idle' && document.getElementById('p-tag').textContent.includes('· to move · claude7')`, 'it runs under claude7');
  await sendPrompt('a step under claude7');
  await until(`[...document.querySelectorAll('.session-result')].some(e => e.textContent.includes('echo: a step under claude7'))`, 'it has a conversation');
  check(await js(`!document.getElementById('btn-move').hidden`), 'a session with a conversation offers Move…');
  await click('#btn-move');
  await until(`document.getElementById('dlg-move').open`, 'Move… asks which account');
  check(await js(`[...document.querySelectorAll('#move-accounts input')].map(i => i.value).join(',')`) === 'demo', 'it offers the shown accounts but its own, one that runs headless only and those not logged in', await js(`[...document.querySelectorAll('#move-accounts input')].map(i => i.value).join(',')`));
  check(await js(`document.getElementById('move-what').textContent.includes('closed first')`), 'it says that a running session is closed first');
  await click('#move-go');
  await until(`!document.getElementById('move-error').hidden && document.getElementById('dlg-move').open`, 'moving without an account is refused in the form');
  await js(`[...document.querySelectorAll('#move-accounts input')].find(i => i.value === 'demo').click()`);
  await shot('9g-move');
  await click('#move-go');
  await until(`!document.getElementById('dlg-move').open && document.getElementById('p-tag').textContent.includes('· to move · demo')`, 'the session goes on under the other account, with its name');
  await until(`[...document.querySelectorAll('#choices button')].map(b => b.textContent).join('|') === 'Exit Claude Code|Change login|Copy to you@example.com and continue'`, 'Claude\'s question about the move shows with its own choices');
  await shot('9h-move-question');
  await js(`[...document.querySelectorAll('#choices button')].find(b => b.textContent.startsWith('Copy to')).click()`);
  await until(`[...document.querySelectorAll('#choices button')].map(b => b.textContent).join('|') === 'Continue|Go Back'`, 'then whether to copy it to this account');
  await js(`[...document.querySelectorAll('#choices button')].find(b => b.textContent === 'Continue').click()`);
  await until(`document.getElementById('screen').textContent.includes('Copied to you@example.com') && document.getElementById('choices').hidden`, 'Continue: it goes on under that account');
  await sendPrompt('a step under demo');
  await until(`[...document.querySelectorAll('.session-result')].some(e => e.textContent.includes('echo: a step under demo'))`, 'and takes prompts there');

  // Stop the page from the page (clb gui --stop).
  await click('#btn-setup');
  await until(`document.getElementById('dlg-setup').open`, 'the Check panel opens again');
  await click('#setup-stop');
  await until(`document.getElementById('dlg-confirm').open && document.getElementById('confirm-text').textContent.includes('No session is closed')`, 'stopping the page asks first');
  await click('#confirm-yes');
  await until(`!document.getElementById('gate').hidden && document.getElementById('gate-why').textContent.includes('was stopped from here')`, 'the page can be stopped from the page');

  // A refused send (a dialog is open) is answered with 409 on purpose; the browser logs that.
  // So is the refused folder name above (400).
  // Refusals the checks above caused on purpose: a wrong folder name, a wrong token and a group
  // called "all" (400), a flag that needs a yes (409). After the page is stopped, its regular questions cannot connect.
  const expected = [['409', '/api/send'], ['400', '/api/folder-add'], ['400', '/api/telegram-save'], ['409', '/api/new'], ['409', '/api/hints'], ['400', '/api/snippet-save'], ['400', '/api/account-add'], ['400', '/api/ws-group'], ['ERR_CONNECTION_REFUSED', ''], ['ERR_EMPTY_RESPONSE', '']];
  const real = problems.filter((p) => !expected.some(([code, path]) => p.includes(code) && p.includes(path)));
  check(real.length === 0, 'the browser reported no errors or blocked content', real);
  ws.close();
} finally {
  chrome.kill();
}
console.log(failures === 0 ? '\nall browser checks passed' : `\n${failures} browser check(s) failed`);
process.exit(failures === 0 ? 0 : 1);
