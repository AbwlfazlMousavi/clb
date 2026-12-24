# clb

Run and control Claude Code and Codex CLI sessions on this Mac: from the terminal, from a full-screen list,
from a page in your browser, and from a private Telegram bot.

A session is the real `claude` or `codex` program running inside its own tmux session. clb starts
it in the folder and under the account you pick, shows what it is doing, types what you send,
presses the keys you choose, and closes it when you say so.

## Codex accounts

Use **All accounts** in the browser to select Codex when adding an account, or choose
**New Codex** in the Telegram bot. Login takes place on the Mac. From the terminal you can
use an existing login or create a separate one.

```sh
clb accounts show codex          # use the existing ~/.codex account
clb accounts add --provider codex # next free name, such as codex2
clb accounts login codex2
clb accounts --check
clb new -a codex2 -p . --attach
```

Each Codex account has its own `CODEX_HOME`. CLB checks login using `codex login status`.
Use `--dir` to choose a folder and `--no-command` to skip creating a shell function.
Set `codex_bin` at the top of ~/.clb/config.toml if CLB cannot find the executable.
Accounts without a provider keep using Claude.

To skip command approval prompts, enable **Auto-approve** under **All accounts** in
the browser or run `clb accounts auto-approve codex2 on`. Omit `on` to check the setting
or use `off` to restore Codex’s own policy. The switch defaults to off for each account.
It adds `--ask-for-approval never` to new and resumed CLB launches, including those
from Telegram. Codex keeps its configured sandbox, so blocked commands can fail without
a prompt. Running sessions and direct shell launches stay unchanged.

Use the same session list, screen, send, key, attach and close commands for both CLIs.
Codex sessions show **running** while the terminal is live. Check the screen for prompts
and progress. Use `--pick` or `--continue` with `clb new` to resume, and `/status` inside
Codex for usage. Hook events, usage feeds, headless mode and conversation moves are
Claude features.

## What clb does and does not do

- You send every prompt and every key press. clb never starts a turn by itself.
- You pick the account. The accounts are always listed in the order of the config file. clb never
  sorts them by usage, never suggests one and never moves work from one account to another by
  itself: a session goes to another account only when you move it (`clb move`), and Claude then
  asks you once more.
- clb never reads, stores or sends a login. It runs `claude` the same way your shell does
  (`CLAUDE_CONFIG_DIR=<folder> claude`) and never calls Anthropic itself. To tell the accounts
  apart, the list of all accounts shows the email and plan that `claude auth status` prints for
  each one; clb keeps neither. Logging in is Claude's own `claude auth login`.
- The usage numbers are the ones Claude itself reports to a status line, written to files by a
  small status-line script of your own (see "Usage numbers" below). clb only reads those files.
- Your account settings and hooks are not changed. A session gets a few extra hooks through
  `--settings`; they only report what happens and cannot decide anything. The one exception is the
  status line of an account clb takes in, put through the usage feed when you use one (see "Usage
  numbers" below).
- Your shell's startup file is changed only when you add an account (`clb accounts add`), and only
  between clb's own two marker lines at its end (see "Accounts" below).

Each account clb launches has to be your own account. clb does not change that rule of Anthropic's
terms; it only launches the logins that already exist on this Mac.

## Install

Install Claude Code or Codex CLI on macOS and sign in to the CLI you use.

```sh
brew tap AbwlfazlMousavi/clb
brew trust --formula abwlfazlmousavi/clb/clb   # Homebrew 7 and later ask for this once
brew install clb
clb init      # writes ~/.clb/config.toml with the logged-in accounts it finds
clb doctor    # checks tmux, claude, the accounts and the config
```

Homebrew builds it from source (Rust is needed only while it builds) and installs tmux with it.
`brew upgrade clb` gets a newer version. Sessions that are already running keep working.

From a checkout instead:

```sh
brew install tmux rust
cargo install --path . --root ~/.clb --bin clb --force
ln -sf ~/.clb/bin/clb ~/.local/bin/clb
```

### Usage numbers

Claude passes its plan usage to a status-line command (`rate_limits.five_hour` and
`rate_limits.seven_day`, each with `used_percentage` and `resets_at`). clb reads them from files
that such a command writes, one per session: `<usage_dir>/<account>/<session>.json`, where
`usage_dir` is set in the config (default `~/.clb/usage`) and `<account>` is the
account's `usage_key` (`claude` for `~/.claude`, `claude-account-3` for `~/.claude-account-3`):

```json
{"seen": 1796295061,
 "five_hour": {"pct": 32.0, "resets_at": 1796300000, "changed": 1796295000},
 "seven_day": {"pct": 74.0, "resets_at": 1796468400, "changed": 1796288212}}
```

Without those files clb works the same; the usage rings are just empty.

With the usage feed (`~/.claude-usage/feed`, a status-line wrapper that writes these files, with
`usage_dir = "~/.claude-usage/sessions"`), an account has numbers only while its status line runs
through the feed, and the feed's installer wraps the accounts that are there when it runs. So when
clb takes in an account later (`clb accounts add`, `clb accounts show`, `clb accounts --rescan`, and
the same on the page and in the bot) it wraps that account's status line the way the installer
does: its own status line inside the feed (the default account's when it has none), a
`settings.json.claude-usage.bak` copy, and a line in the feed's `install.json`, so the feed's own
uninstall puts it back. When something later rewrites an account's `settings.json` without the
feed (Claude Code's `/statusline`, another tool's installer, a hand edit), that account would go
quiet and its usage would stay as old as that moment. So whenever clb shows usage (at most once a
minute) it puts the status line of a shown account back through the feed, wrapping the new one, if
the feed's `install.json` still lists that folder (after the feed's own uninstall nothing is put
back). `clb doctor` names a shown account whose status line does not go through the feed;
`clb accounts show <name>` puts it through.

## On the Mac

```sh
clb                                   # the full-screen list
clb accounts                          # accounts and their latest usage numbers
clb accounts --all                    # every Claude account on this Mac: shown or hidden, command, folder, login
clb accounts add                      # a new account: claude7, ~/.claude-account-7, the command `claude7`
clb accounts login claude7            # log in to it (Claude's own login, in this terminal)
clb accounts hide claude5             # leave it out of clb; `clb accounts show claude5` brings it back
clb accounts --rescan                 # add accounts you logged in to since `clb init`
clb new -a claude3 -p ~/some/project  # start a session in any folder (add --attach to open it at once)
clb new -a claude -p . -- --model opus --permission-mode plan   # flags after -- go to claude
clb folder add work ~/some/project    # save that folder under the name `work`
clb new -a claude3 -p work            # start a session in the saved folder
clb new -a claude3 -p work/api        # … or in the folder `api` inside it
clb ls                                # sessions: state, age, folder, last result
clb ls --others                       # also Claude sessions not started by clb (read only)
clb ws                                # the workspaces: one per folder that sessions run in
clb hw                                # how busy this Mac (and a second machine) is: CPU, memory, GPU
clb usage <id>                        # read Claude's own /usage screen (the Fable weekly limit is only there)
clb usage api                         # an API account: what its sessions spent, and its credit left
clb ls -w shop                        # only the sessions of the workspace `shop`
clb ws group review <id> <id>         # put sessions into a group of your own, `review`
clb attach <id>                       # the real screen; F12 or Ctrl+\ leaves it running
clb send <id> fix the failing test    # type text and press Enter
clb send <id> /compact                # any slash command works, typed as at the keyboard
clb send <id> --now stop, use the other file   # while Claude works: not queued, sent now (Ctrl+X Ctrl+S)
clb suggest <id>                      # the next prompt Claude suggests, if it shows one
clb key <id> down enter               # press keys: 1-9 up down left right enter esc tab stab space bs pgup pgdn
clb choose <id> 2                     # pick the second choice of the open dialog (with or without numbers)
clb answer <id> make it purple        # answer Claude's question in your own words ("Type something.")
clb hints <id> /mo                    # what Claude suggests for a /command (or @file) being typed; --more reads further
clb screen <id>                       # print the screen (--history 20000: with everything before it)
clb result <id>                       # the last result in full
clb cancel <id>                       # stop the running turn (Esc)
clb close <id>                        # end the Claude process (clb close --all for every session)
clb rm <id>                           # forget a closed session (clb rm --ended: all of them)
clb rename <id> login work            # give the session a name of your own (no name: Claude's own again)
clb resume login work                 # open an ended session again: same conversation, folder, account, name
clb move <id> claude7                 # go on with a session's conversation under another account
clb mode <id>                         # the next permission mode (auto, manual, accept edits, plan)
clb model <id> sonnet                 # change the model of a running session (no name: show it)
clb new -a claude3 -p work --continue # go on with the most recent Claude conversation in that folder
clb new -a claude3 -p work --pick     # choose from Claude's list of earlier conversations there
```

`<id>` can be the id, the start of it, or the session's name.

### Accounts: all of them, new ones, and which ones clb shows

Each Claude account is a config folder of its own (`~/.claude` for the default one,
`~/.claude-account-N` for the others), with its own login. A shell command such as
`claude3() { CLAUDE_CONFIG_DIR="$HOME/.claude-account-3" claude "$@"; }` runs Claude under it.

- **All of them.** `clb accounts --all` lists every Claude account on this Mac: the ones in clb's
  config, the config folders in your home folder, and the folders your own shell commands run
  Claude with (read from `~/.zshrc`, `~/.zprofile`, `~/.zshenv`, `~/.bashrc`, `~/.bash_profile`,
  `~/.profile`). Each row says whether clb shows it, its command, its folder, and whether it is
  logged in, as whom and on which plan (what `claude auth status` prints), with how many of its
  sessions run.
- **A new one.** `clb accounts add [name]` makes a new account under the next free `claudeN` (or the
  name you give): its own folder (`~/.claude-account-7`, or `--dir <folder>`), its own shell
  command (`claude7`), and a place in clb. Then `clb accounts login claude7` runs Claude's own
  login for it (the browser opens), or run `claude7` in a new terminal. The command is written at
  the end of `~/.zshrc` (`~/.bash_profile` for bash), between `# >>> clb accounts >>>` and
  `# <<< clb accounts <<<`; clb changes no other line, keeps the file as it was in
  `~/.clb/zshrc.before-clb`, and changes a startup file that is a link where it really is.
  `--no-command` writes no command. A name or folder that is taken already is refused: the
  name of another account, a function or alias in a startup file, or a program on the PATH.
- **Show or hide.** `clb accounts hide <name>` leaves an account out of clb: it has no card, it is
  not offered for a new session (on the page, in the bot, in the full-screen list) and `clb new`
  refuses it. Its sessions that run already go on and stay listed. That is `hidden = true` in its
  `[[accounts]]` block of the config; nothing else changes, and its folder and login are not
  touched. `clb accounts show <name>` shows it again, and adds an account clb did not have yet
  (one of `--all`) to the config.

On the page, **All accounts** next to the account cards is the same list, with a switch on each row
to show or hide that account, **Log in** for one that is not logged in (Claude's login opens in a
Terminal window), and a form to add a new account. In the bot, **Accounts → All accounts** lists
them with a button each that shows or hides it, and **New account** adds one. A change made in
any of the three reaches the others by itself.

### Dialogs, own answers, and Claude's hints

When Claude asks something, the session waits and `clb screen <id>` shows the dialog.

- **A choice**: `clb key <id> 2` presses its number, or `clb choose <id> 2` picks the second choice
  by its place in the list. `choose` also works for dialogs whose choices have **no numbers**, such
  as the first one in a new folder ("No, exit" / "Yes, I trust this folder"): clb moves the cursor
  to the choice, checks on the screen that it is there, and only then presses Enter.
- **An answer in your own words**: Claude adds the choice "Type something." to its questions.
  `clb answer <id> <text>` picks it, types your text into it and presses Enter. A dialog without
  that choice (a permission prompt) is not touched.
- **Hints**: `clb hints <id> /mo` or `clb hints <id> @src/` prints what Claude itself suggests while
  that is being typed: its commands, your own commands and skills, files and folders. clb keeps no
  list of its own. It types the word into the session's input box, reads the list Claude draws
  next to the box (under it in newer versions of Claude Code, above it in older ones), and takes the word out again. Claude shows a few rows at a time and scrolls with
  the down arrow; `--more` reads further down the same list (up to 60). For `@../` Claude lists
  what is in the folder above as plain paths, which are read too; for `@..` it looks for files with
  dots in their names, so clb puts the folder above (`../`) first. A name Claude had to cut
  short on the screen (`…:long-plugin-command`) is not offered, because it cannot be written from
  what is shown; type such a command yourself.

Text and hint requests are held back while a dialog is open, including Claude's own lists that no
hook reports (the list of models, the question about a new folder): clb sees those on the screen.

### The Fable limit, and the machines

- **Fable.** Claude reports two limits to its status line: 5 hours and 7 days. Those are the two
  rings on an account's card. The Fable models have a weekly limit of their own ("Current week
  (Fable)"), which Claude shows only on its `/usage` screen: no hook, file or status-line field
  carries it. So it is read from that screen on request: `clb usage <id>`, or the small **⟳** on
  an account's card. clb opens `/usage` in a session of that account that waits for a prompt, reads
  the bars, and closes it with Esc. What was read is kept per account in `~/.clb/limits.json` and
  shown as a third ring, with how long ago it was read and how long until it starts afresh. It is
  never read by itself. The same screen shows the 5-hour and the weekly limit: for each, the newer
  of the two readings (the status line's or the screen's) is the one shown everywhere.
- **API accounts.** An account that pays per use (an API key, also one given through
  `apiKeyHelper`, or a Console login; run headless) has no limits: Claude's `/usage` shows only
  what the session it is opened in has cost. So its card shows what all its sessions spent, as
  Claude reported it after each turn (forgotten sessions still count), and what is left of its
  credit: Claude Code is not told the balance, so say what the Console shows (`clb accounts credit
  <name> 87.50`, or **$** on the card) and clb counts down from it. **⟳** counts again;
  `clb usage <name>` says the same. Kept in `~/.clb/credit.json`.
- **Machines.** `clb hw` and the page's top line show how busy this Mac is: CPU (the load against
  the number of threads), memory and GPU, read with `sysctl`, `vm_stat` and `ioreg`. A second
  machine (a build server, a shared dev PC) is shown next to it when `remote_host` in the config
  names it: it is asked over ssh every few seconds with one short read-only command, over one ssh
  connection that stays open while the page is served. Its CPU is how busy the CPU really was over
  the last second (`/proc/stat` read twice), not the load: the load also counts what waits for the
  CPU, over a minute, so a busy machine would always show 100%. When ssh lands in a container there,
  set `remote_ram_gb` to the machine's memory, and `remote_capacity_file` to a file the host writes
  with lines such as `LOAD1=…`, `CPU_PCT=…`, `MEM_AVAIL_GB=…`, `STATE=…`, `WHY="…"`. A container sees
  only the CPU threads it may use; a `CPU_PCT` from the host counts all of them, and is taken first.
  A reading older than 30 seconds is drawn faded on the page.

### Workspaces

The sessions that run in the same folder are one workspace. It is named after the folder, or
after the name the folder was saved under (`clb folder add`). Nothing is stored for it: it is
there while a session of it is. `clb ws` lists them; `clb ls -w <name>` shows one.

You can also make **groups** of your own: a group is a workspace that is not a folder. Put any
sessions into it, from any folders; a session in a group is shown in that group only, not in
its folder's workspace, until you take it out again. A resumed session stays in its group, and
groups are kept (also empty) until you remove them:

```sh
clb ws group review k3f9 a1b2   # into the group `review` (made when there is none)
clb ws ungroup k3f9             # back to its folder's workspace
clb ws rename review checks     # another name
clb ws drop checks              # remove the group; its sessions go back to their folders
```

- **Page**: when sessions run in more than one folder, a switch appears above the session list:
  **All** and one entry per folder, each with its number of sessions and a dot per session in the
  colour of its state. Choosing one shows that folder's sessions only, goes back to the session
  you last used there, and puts its folder into the New session form. Your groups come first,
  marked with a small square; **+ Group** makes one, **✎** renames or removes it. Drag a session's
  card onto a group to put it in (onto its own folder to take it out again), or choose the
  group under **Workspace** next to the session's folder. A new session started while a group
  is chosen goes into that group.
- **Telegram**: the menu gets **◀ ▣ name ▶**. The arrows shift between the workspaces (and "all");
  the menu and the session list then show that folder's sessions only, a message goes to the
  workspace's session when it has just one, and New session offers the workspace's folder first.
  The middle button lists every workspace.

### The whole conversation, send now, suggestions, tables

- **Everything a session printed can be read.** Claude's newer full-screen mode keeps the
  conversation inside Claude, and the terminal then has no earlier lines at all. So clb starts
  sessions in Claude's classic screen mode (`CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=1`, Claude's own
  documented switch), where everything it prints stays in the terminal: `clb screen <id> --history
  20000`, scrolling up on the page, **↑ Earlier** in Telegram. `scrollback = false` in
  `~/.clb/config.toml` leaves the choice to Claude. A session that does run in the full-screen
  mode (one started before this, or with `scrollback = false`) is scrolled with Claude's own keys
  instead: `clb key <id> pgup` / `pgdn` / `top` / `bottom`, and the same as buttons on the page and
  in Telegram. That scrolls it inside Claude, also for anyone attached.
- **Send now.** Text sent while Claude is working is queued; Claude takes it after the step it is
  on. `clb send <id> --now <text>` sends it with Claude's own "send now" keys (Ctrl+X Ctrl+S):
  Claude takes it, and anything queued before, right away. `clb key <id> now` presses only those
  keys, for what is queued already.
- **Claude's suggested next prompt.** Some seconds after a turn Claude shows one, dimmed, in its
  empty input box. No hook reports it, so clb reads it off the screen: `clb suggest <id>`. The
  page shows it above the text box (a click puts it there, to change or send); the bot sends it
  with a button to send it and one to copy it.
- **Files, pictures and long pastes on the page**, as in Claude's own input box. Drop files or
  pictures anywhere on the page, paste a picture (a screenshot, say), or press **Attach**: a
  picture goes into the message as `[Image #1]`, any other file as `[File #2 name]`. A paste with
  three or more line breaks, or longer than 800 characters, is folded into `[Pasted text #3 +30
  lines]`; pasting the same text again (or **Expand** under the box) puts the whole text in the
  box. Under the box each block is listed, with × to take it out. A browser never gives a page a
  file's path, so the page sends the file to the Mac when it is put in (at most 32 MB); clb keeps
  it in `~/.clb/files` for 30 days. When the message is sent, each picture's path is pasted into
  Claude on its own, the way a picture dropped into its terminal arrives, so Claude attaches it
  (it shows `[Image #N]`); any other file is named by its path, which Claude can read (it may ask
  to, as for any file outside the project).
- **Tables.** Claude writes a table in an answer as Markdown. The page's **Last result** draws it
  as a table. The bot sends such a result as a Telegram *rich message* (`sendRichMessage`, Bot API
  10.1 and later), in which Telegram draws the table; where that is refused, the table is drawn
  with fixed-width text in an ordinary message.

### Names, and coming back to a session

A session is listed under the name **Claude itself gives it** once the conversation has a subject
(clb reads it from the title Claude sets for its terminal). Until then it is listed under the
saved folder's or the folder's name. `clb rename <id> <name>` gives it a name of your own, and
`clb rename <id>` with no name takes yours away again. A running session is also renamed inside
Claude, with Claude's own `/rename`, so Claude's list of conversations and `claude --resume` show
the same name. If you rename it inside Claude later, that newer name is the one shown.

A closed session stays in `clb ls --all` for 30 days, about as long as Claude keeps a
conversation. `clb resume <id or name>` opens it again: the same Claude conversation, in the same
folder, under the same account, with the same name and the flags it was started with.
`clb rm <id>` forgets one closed session and `clb rm --ended` forgets them all; that only removes
them from clb's lists, the conversations stay in Claude's own history.

The closed sessions have their own place everywhere, with Resume and Forget on each one:
**Closed sessions** in the page's list on the left (with "Forget all closed sessions"),
**Closed sessions** in the Telegram menu (with "Forget all"), and `e` in the full-screen list
(Enter resumes the selected one, `f` forgets it).

For a conversation that was not started with clb, start a session in its folder with `--continue`
(the most recent one) or `--pick` (Claude shows its list; choose with the keys).

### Move a session to another account

For a task that one account started and another should finish, for instance when the first one
has reached its limit: `clb move <id or name> <account>`, **Move…** on the page (beside
Terminal), or **Move** on the session's card in the bot. A running session is closed first (a turn
that is running stops). Claude's record of the conversation is copied into the other account's
config folder (the conversation, its long tool results and its file history), and the session
opens there with that conversation, in the same folder, with the same name and flags, in its
place in the list. The account it came from keeps its own copy.

Claude sees that the conversation was started by another account and asks once what to do. clb
never answers that question for you; the page and the bot show it with its choices like any other:

- **Copy to … and continue**, then **Continue**: it goes on under the new account
  (`clb choose <id> 3`, then `clb choose <id> 1`). Claude goes on in a copy of its own, under a
  new conversation id, and clb removes the copy it made, so the account does not list the
  conversation twice.
- **Exit Claude Code**: it is not moved. The session ends and stays with the account it came
  from, where `clb resume` opens it again with no question. The same happens when a session is
  closed or moved on before the question is answered.

A headless session cannot be moved: it has no screen for Claude's question.

### Model and mode

`clb mode <id>` goes to Claude's next permission mode, as Shift+Tab does at the keyboard: auto,
manual (asks before each action), accept edits, plan. `clb mode <id> --show` only says which one
it is. It is refused while a dialog is open, because there Shift+Tab would answer the dialog.

`clb model <id> <name>` changes the model with Claude's own `/model` (`opus`, `sonnet`, `haiku`, or
a full model name); `clb send <id> /model` shows Claude's list on the session's screen instead.
**Claude saves the model you choose as the default for new sessions of that account.** To use a
model for one session only, start the session with it: `clb new … -- --model sonnet`.

### Headless sessions (`claude -p`)

Some plans pay only for Claude without its interactive window: `claude -p` and the Agent SDK. An
API credit that covers "Claude Code via the Agent SDK and `claude -p`" is one; an interactive
session on such an account fails with "Credit balance is too low". clb runs those accounts as
**headless sessions**:

```
clb new -a api -p work --headless --prompt 'fix the failing test'
clb new -a api -p work -- -p --model sonnet     # -p after -- asks for the same
clb accounts headless api on                    # every new session of `api` is headless
clb accounts credit api 87.50                   # what the Console shows left: clb counts down from it
```

A headless session is a session like the others: it is listed, has a card on the page and in the
bot, is sent prompts (pictures too), is stopped, closed and resumed (it comes back headless). Its
pane runs Claude in its streaming mode (`claude -p --input-format stream-json --output-format
stream-json`) under a small runner of clb's, which shows the prompts, Claude's text, the tools it
uses and what each turn cost, so `clb screen` and `clb attach` show the turn as it runs; a line
typed into the attached pane is sent as a prompt.

- **Permission prompts** come to clb (`--permission-prompt-tool stdio`) and are drawn like
  Claude's own: answer them with `clb choose <id> <n>`, `clb key <id> 1` or Esc, on the page or in
  the bot. "Yes, and don't ask again" keeps the rule Claude suggested; No refuses and stops the turn.
- **`clb mode`** and **`clb model <name>`** are asked of Claude directly; the model changes for
  that session only.
- Not there, because only Claude's window has them: `!` shell lines, keys other than the
  choices and Esc, Claude's `/command` and `@file` suggestions, `/usage`, and questions Claude asks
  with choices (it is told to decide itself and say what it chose). A message sent while Claude
  works waits, and Claude takes it when it can.
- clb sets `--input-format`, `--output-format`, `--permission-prompt-tool` and
  `--replay-user-messages` itself; they cannot be given by hand.

### Saved folders

A session can start in any folder on this Mac. A folder you use often can be kept under a name,
so you do not type its path again:

```sh
clb folder add work ~/Projects/work         # save a folder under the name `work`
clb folder add here                         # save the folder you are in now as `here`
clb folder ls                               # the saved folders
clb folder rm work                          # forget the name; the folder itself is not touched
```

Wherever a folder is asked for, you can then give the name (`work`) or the name and a folder
inside it (`work/api`). A session started by the name alone is listed under that name, so
`clb send work …` and `clb attach work` reach it. Text that starts with `/`, `~` or `.` is always
read as a path, never as a name. A name is one word: letters, digits, `-`, `_` and `.`.

The saved folders are offered in every place a session can be started:

- the full-screen list: after choosing the account, ↑ and ↓ go through the saved and recent
  folders, Tab completes, Ctrl+S saves the folder in the box under a name;
- the page: buttons above the folder box, with the folders inside the chosen one listed below it,
  and a box to save the current folder under a name;
- Telegram: the saved folders are the first buttons (★), and "Folders inside" lets you go into a
  folder inside one, level by level, without typing.

`clb --help` lists every command with examples, and `clb <command> --help` explains one command
with its own examples.

In the full-screen list: `n` new session (account, then folder; Tab completes the path), `Enter`
opens the selected session (F12 comes back), `s` sends text, `c` stops the turn, `x` closes,
`r` refreshes, `q` quits.

### States

| State | Meaning |
|---|---|
| starting | Launched; the CLI has not reported a session yet. |
| needs attention | Still not started after 8 seconds. Usually the folder-trust question. |
| idle | Waiting for a prompt. |
| busy | A turn is running. |
| waiting for shell response | The turn is over, but a shell command it started keeps running in the background (also `waiting for 2 shell responses`, `waiting for 2 background tasks`, `waiting for 1 agent`). Claude goes on by itself when it comes back. A prompt can be typed meanwhile. |
| waiting: … | A dialog is open (permission, question, a picker). |
| error: … | The turn failed, or `claude` exited with an error (the screen shows why). |
| ended | The process is gone. For 30 days the last result can be read and the session resumed. |

The state comes from two places. Claude's hooks report a prompt, a dialog and the end of a turn.
They do not report a shell that keeps running in the background, Claude going on by itself when
that work comes back, or a turn interrupted at the keyboard. Claude's own status line under its
input box shows all of that (`· 1 shell ·`, `· esc to interrupt`), so clb reads it there every
couple of seconds and corrects the state: "idle" becomes "waiting for shell response" or "busy",
and a "busy" that no longer shows `esc to interrupt` becomes "idle".

While a dialog is open, or while a session is still starting, typed text is refused: Enter after
it could pick an answer by accident. Look at the screen, answer with keys, or use
`clb send --force`. clb never answers a dialog by itself, including the folder-trust question.

## The page in your browser

```sh
clb gui            # serves the page and opens it; Ctrl+C stops it
clb gui -d         # the same, kept running in the background
clb gui --stop     # stop serving it
clb gui --no-open  # only print the link
```

The **Help** button on the page explains every part of it. The page itself says little: usage is
drawn as rings, the top line is a bar of the sessions' states with a count per state, each
workspace has a dot per session, and the words are in tooltips and in Help.

The page shows the accounts with their usage, the sessions, and for the selected session its live
screen and its last result. From it you can start a session (account, folder, optional name and
flags), type a prompt or a `/command` (Enter sends, Shift+Enter makes a new line), press keys,
stop the running turn, close a session and forget an ended one. Persian text is shown correctly.

Everything a `clb` command does can be done on the page (a test fails if a command is ever added
without its place there):

| In a terminal | On the page |
|---|---|
| `clb doctor`, `clb accounts --check` | **Check**: the same checks, and "not logged in" on an account's card |
| `clb init`, `clb accounts --rescan` | **Check → Look for new accounts** (adds accounts you logged in to later; changes nothing else) |
| `clb accounts`, `clb ls`, `clb ls --all`, `clb ls --others` | the account cards (usage as two rings), the session list, **Ended**, **Not started by clb** |
| `clb accounts --all`, `clb accounts show` / `hide` | **All accounts**: every account on this Mac, with a switch on each to show or hide it |
| `clb accounts add`, `clb accounts login` | **All accounts → Add an account**, and **Log in** on a row (Claude's login in a Terminal window) |
| `clb ws`, `clb ls -w` | the workspace switch above the session list |
| `clb ws group / ungroup / rename / drop` | **+ Group** and **✎** in the switch; drag a card onto a group, or **Workspace** next to the session's folder |
| `clb hw` | the two machines in the top line: three bars each for CPU, memory and GPU |
| `clb usage` | **⟳** on an account's card; the Fable limit then shows as a third ring (an API account: what it spent) |
| `clb accounts credit` | **$** on an API account's card |
| `clb new` with `--name`, flags after `--`, `--attach` | **New session**, with "Also open it in a Terminal window" |
| `clb attach` | **Open in Terminal**: the real screen in a Terminal window |
| `clb send`, `clb send --force`, `clb send --now` | the text box, **Send anyway**, **Send now** while the session is busy (also Ctrl+Enter / ⌘+Enter); files and pictures dropped, pasted or attached into it |
| `clb suggest` | "Claude suggests: …" above the text box; a click puts it into the box |
| `clb key` | the keys under the screen, **More keys** for 5–9, 0, PgUp, PgDn, or click the screen and use the keyboard |
| `clb choose` | the open dialog's own choices as buttons under the screen, in Claude's words (also for choices without numbers) |
| `clb answer` | the text box while a question is open: the button says **Answer**, and the text goes into "Type something." |
| `clb hints`, `clb hints --more` | the list above the text box while you write a word that starts with `/` or `@`, anywhere in your text; choosing from it puts the choice into the text in place of that word; **More…** reads further |
| `clb screen`, `clb screen --history` | the live screen; scroll to its top for earlier lines, or **Earlier lines** (up to "all"); **Start / ↑ Earlier / ↓ Later / Latest** for a session in Claude's full-screen mode |
| `clb result`, `clb cancel`, `clb close`, `clb close --all`, `clb rm` | **Last result**, **Stop turn**, **Close**, **Close all**, **Forget** |
| `clb rename`, `clb resume` | **Rename** next to the session's name, **Resume** on a closed session |
| `clb move` | **Move…** beside Terminal: the account to go on under, then Claude's question under the screen |
| `clb rm`, `clb rm --ended` | **Forget** on a closed session, **Forget all closed sessions** |
| `clb mode`, `clb model` | **Next mode** and **Change model**, under the session's folder |
| `clb new --continue`, `clb new --pick` | **Conversation** in the New session form |
| `clb folder add / ls / rm` | the saved-folder buttons and **Save folder** in the New session form |
| `clb serve -d`, `clb stop`, `clb pair`, `clb lock`, `clb unlock` | **Telegram**: save the token and proxy, pair, start, stop, lock, unlock |
| `clb gui --stop` | **Check → Stop serving this page** |
| `clb --version`, `clb --help` | the version next to the title, **Help** |

**The most sessions at once.** Settings on the page has **Most sessions running at once** (1 to
500). It writes the `max_sessions` line of the config file and changes nothing else in it; a new,
resumed or moved session is refused when that many run already.

**Keyboard, search, colours.** With **Keyboard to the screen** on (Settings, or the **Keys**
switch above the screen; on by default) the arrow keys, Tab, Shift+Tab, Space, PgUp and PgDn go to
the session while you are not typing in a field; with the screen clicked, Enter, Esc, Backspace and
the digits go there too. **Search** in the top line narrows the session list (id, name, account,
model, state, folder, last result). Each folder has a colour: the line on its sessions' cards and
its name on them. Each workspace in the switch has a **+** that starts a session in its folder,
asking only for the account and a name. "Closed sessions" is folded until you open it, and it
stays as you leave it (kept in `~/.clb/ui.json`, with the keyboard setting); Resume and Forget
show under a closed session once you click it.

**The screen fills its box.** While the page shows a session, the session's terminal gets the
width of the screen box, as in a Terminal window, so Claude's screen fills it (and at least the
config's rows, more on a tall window). When the page
moves to another session or is closed, the session gets back the size from the config (`cols`,
`rows`: the size the phone reads well) about 45 seconds later. A Terminal window attached to the
session keeps its own size.

**Your own order.** Drag a running session's card up or down the list to give it another place
(on a touch screen: hold it a moment, then drag; Esc while dragging puts it back), or press
Alt+↑ / Alt+↓ on a card. The order is kept, also for a session you resume.

**Going back through what you sent.** As in a terminal, **↑** in the text box (on its first
line) brings back the last prompt or `/command` you sent to this session, ↑ again the one before,
and **↓** goes forward again, past the newest to what you were writing. It covers what was sent
from the page, the bot, `clb send` or the session's own window, and comes along when the session
is resumed. A secret snippet comes back as its text; commands clb typed for its own buttons
(`/rename`, `/model`, `/usage`) are not in it.

**Snippets.** Text you use often (a prompt, a path, a credential) can be saved once under a name.
The names are small chips above the text box: a click puts that snippet into your text where the
caret is, or in place of what is selected. The **+** chip adds, changes and removes them. They are
kept in `~/.clb/snippets.json`, readable by you only, and a session cannot read that folder. A
snippet marked **Secret** is never shown on the page, and clb's own records of what was sent
(`events.jsonl`) hold its name in place of its text. What you put into a prompt is still sent to
Claude like anything else you write, and Claude may repeat it in an answer.

It follows the same rules as everything else in clb:

- While a dialog is open, text is not typed. The page keeps it and offers "Send anyway", which
  asks once more.
- A key press counts only for the screen you were looking at. If the screen changed in the
  meantime, nothing is pressed and the new screen is shown.
- Accounts are listed in the config's order, and none is chosen for you.
- A flag that switches the permission prompts off (`--dangerously-skip-permissions`,
  `--permission-mode bypassPermissions`, `--mcp-config`, `--plugin-*`, `--channels`,
  `--remote-control`) is used only after you confirm it in a dialog. The Telegram bot never
  accepts these.

How it is kept private:

- The server listens on `127.0.0.1` only. Nothing outside this Mac can connect to it.
- Every action needs a key that exists only in the link `clb gui` opens. The key is in the part of
  the link after `#`, which a browser never sends anywhere; the page removes it from the address
  bar and keeps it for that tab only. A new key is made every time the page is started, so an old
  link stops working.
- The key is sent in a request header and the server checks where each request comes from, so
  another web site open in your browser cannot use the page.
- The page loads nothing from the internet, and everything that comes from a session is shown as
  plain text.

Open the page with `clb gui` each time, not from a bookmark. If the page says it needs its link,
run `clb gui` again.

## Telegram

All of this can also be done in the page's **Telegram** panel instead of the terminal.

1. In Telegram, talk to `@BotFather`: `/newbot`, then copy the token. In BotFather also turn off
   "Allow Groups" and inline mode for the bot.
2. Put the token in `~/.clb/config.toml` under `[telegram]` yourself. The file must stay private
   (`chmod 600`); clb refuses to run the bot otherwise.
3. `clb pair` prints a code. Send that code to your bot. That chat becomes the only chat the bot
   listens to.
4. `clb serve` runs the bot in the terminal (Ctrl+C stops it). `clb serve -d` keeps it running in
   the background; `clb stop` ends it. Sessions keep running either way.

If Telegram cannot be reached from your network, set `proxy` in the config
(`socks5://host:port` or `http://host:port`). It is used for Telegram only.

Using the bot. Nothing has to be typed as a command; everything has a button:

- **The buttons at the bottom of the chat** are always there: Sessions, New session, Screen, Stop,
  Closed, Menu. The same things are behind Telegram's menu button next to the text box (`/menu`,
  `/sessions`, `/newsession`, `/closed`, `/screen`, `/stop`, `/accounts`, `/guide`). The command
  list is set for your chat only.
- **Menu** shows an overview with one short row per open session (state, id, account, name) and
  keeps that message up to date by itself for 30 minutes; a button with each session's id opens
  it. Below it: Sessions, New session, Closed sessions, Accounts, Guide and Lock.
- **New session**: pick the account (its usage numbers are on the button), pick a saved or recent
  folder or type a path, then Start.
- **Accounts** shows each account's usage. **All accounts** lists every Claude account on the Mac
  (✅ shown in clb, ⬜ hidden) with its command, folder and login; tapping one shows or hides it.
  **New account** adds one under the next free name or one you send, with its own folder and
  shell command; **Log in** opens Claude's login in a Terminal window on the Mac (the login goes on
  in the browser there).
- **Talking to Claude**: open a session (tap its id) and write. Opening a session is choosing to
  work in it: your messages are typed into it for the next 30 minutes of use. With only one session
  open you do not have to open it first. Replying to one of a session's messages always types into
  that session. Screen and Stop at the bottom act on the same session.
- **When Claude asks something** you get its screen with one button per choice, in Claude's own
  words ("1. Yes", "2. Blue", or "Yes, I trust this folder" for a dialog without numbers). If the
  question has the choice "Type something.", you can instead just send a message: it is written as
  your own answer. Under the choices are ↑ ↓ Enter Esc; **More keys** shows every key.
  Buttons belong to the screen they were sent with: a button from an older screen presses nothing
  and shows you the current screen.
- **/ Commands** and **@ Files** on a session's card show what Claude itself suggests (see
  "Dialogs, own answers, and Claude's hints" above). Tap a command to run it. Tap a folder to look
  inside it; tap a file and it is put in front of your next message as `@path`. **More…** reads
  further down Claude's list; one word sent right after opening the list searches it.
- **Inside your own text**: write `@` and the start of a file name anywhere in a message
  (`fix @mai please`), or start a message with `/` and the start of a command (`/comp`). Telegram
  cannot show hints while you type, so the bot does it when the message arrives: if that word is
  not complete, the message waits and you get Claude's suggestions for it as buttons. Tap one and
  it is put into your text in place of the word (a folder shows what is inside it next), then the
  text is sent. **Send as written** sends it unchanged, **Do not send** drops it. A file that
  exists, a command Claude knows, and a word Claude suggests nothing for go straight through.
- Every other message is typed as it is, so `/compact`, `/usage` and every other Claude command
  also work when typed. To type something exactly as it is, or a command the bot uses itself,
  double the slash: `//menu`.
- **While Claude works**, the message under your prompt ("· sent") shows what the session is doing
  (the last lines above Claude's input box) and updates itself every few seconds, with **Stop
  turn** and **Screen** under it; when the work is over it says how long it took. A message you
  send meanwhile is queued, and its **Send it now** button makes Claude take it right away.
- When a turn ends you get the result; a table in it is drawn as a table. Some seconds later, if
  Claude suggests a next prompt, you get it with **▶ Send it** and **Copy it, to change it first**.
- **Screen** messages are never cut off, and **↑ Earlier** / **↓ Later** / **Latest** under them
  go through everything the session printed.
- A session's card also has Full result, Stop turn and Close, **Rename** (send the new name as the
  next message; `-` goes back to Claude's own name), **Model** (Claude's list of models, answered
  with the buttons) and **Next mode**, and **Move**: tap another account and the session goes on
  there; Claude's question about that comes next, with its choices as buttons.
- **Closed sessions** (in the menu and in Sessions) lists what was closed in the last 30 days.
  Each one has its own **Resume**, **Result** and **Forget** button there, and **Forget all**
  empties the list after a yes.
- When starting a session, "Continue the last one" and "Pick an earlier one" open an earlier
  Claude conversation of that folder instead of a new one.
- Nothing is sent for a session while a terminal is attached to it on the Mac.

A **Telegram Mini App** (the page opened inside Telegram) is not part of clb. Telegram only opens
Mini Apps from a public `https://` address, and clb's page listens on this Mac only, on purpose.
See "The page in your browser" for why.

What the bot ignores, without answering: any other chat, groups, forwarded messages, messages sent
through other bots, edited messages, anything that is not text, and messages older than 90 seconds
(so nothing that queued up while the Mac was asleep or the bot was off gets typed later).

From Telegram these `claude` flags are refused: `--dangerously-skip-permissions`,
`--permission-mode bypassPermissions`, `--mcp-config`, `--plugin-*`, `--channels`,
`--remote-control`. Use them on the Mac itself: `clb new` in a terminal, or the page (which asks
you to confirm).

**Lock** freezes the bot. Only `clb unlock` on the Mac turns it back on.

### Before you rely on it

- Turn on two-step verification in Telegram. Whoever controls your Telegram account controls these
  sessions, and a session can run commands on the Mac.
- Results and screens you receive are stored on Telegram's servers. Do not send secrets through
  the bot.
- If a session cannot open files in Desktop, Documents or Downloads, give Full Disk Access to the
  terminal app that starts clb.

## Files

| Path | What |
|---|---|
| `~/.clb/config.toml` | Accounts, sizes, the bot token and the paired chat (mode 0600). |
| `~/.clb/run/tmux.sock`, `~/.clb/tmux.conf` | clb's private tmux server. Your own tmux is not touched. |
| `~/.clb/sessions/<id>/meta.json` | How the session was started. |
| `~/.clb/sessions/<id>/settings.json` | The extra hooks for this session. |
| `~/.clb/sessions/<id>/events.jsonl` | What happened: hook reports and every action clb took. |
| `~/.clb/locked` | Exists while the bot is locked. |
| `~/.clb/run/gui.json` | Where the page is served and its key, while it is running (mode 0600). |
| `~/.clb/recent.json` | The folders sessions were started in most recently. |
| `~/.clb/folders.json` | The folders saved under a name. |
| `~/.clb/limits.json` | What was last read from Claude's `/usage` screen, per account. |
| `~/.clb/snippets.json` | The saved snippets (mode 0600). |
| `~/.clb/layout.json` | Your groups and your order of the sessions (mode 0600). |
| `~/.clb/files/` | Files and pictures put into a message on the page (mode 0700, each file 0600); each is removed after 30 days. |
| `<account folder>/projects/<folder>/<conversation>.jsonl`, the folder of the same name, `<account folder>/file-history/<conversation>` | Written by `clb move` into the account a session moves to: a copy of the conversation, removed again once Claude has answered for it (see "Move a session to another account"). |
| `~/.clb/zshrc.before-clb` | Your `~/.zshrc` as it was before `clb accounts add` last wrote a command into it. |
| `~/.zshrc`, between `# >>> clb accounts >>>` and `# <<< clb accounts <<<` | The shell commands of the accounts `clb accounts add` made. |

A session is denied read and edit access to `~/.clb` (where the bot token is).

Read only: the usage files (`usage_dir`). An account's `settings.json` only when its status line
is put through the usage feed (with a backup beside it). Never touched: the accounts'
`.claude.json`, credentials and the Keychain.

## Tests

```sh
cargo test
```

The tests use a real tmux server on a private socket, a stand-in for the CLI
(`src/bin/fake-claude.rs`), a fake Telegram server on localhost and the page's own server. They
start no real Claude session and use no plan usage.

The page itself can be checked in a real browser. This needs Google Chrome and Node 22 or newer;
a headless Chrome with its own empty profile clicks through the page against the stand-in CLI:

```sh
cargo build && sh tests/browser-check.sh
```

## Remove

```sh
clb close --all; clb stop; clb gui --stop
brew uninstall clb && brew untap AbwlfazlMousavi/clb   # or: rm ~/.local/bin/clb
rm -rf ~/.clb
```
