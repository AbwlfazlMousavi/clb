use crate::config::{write_private, Config, Ctx};
use crate::keys::Key;
use crate::paths::Paths;
use crate::state::SessionView;
use crate::util::{fmt_dur, home_dir, now_secs, one_line, short_path, sleep_ms};
use crate::{accounts, agents, close, control, daemon, doctor, folders, gui, headless, hints, hook, input, launch, naming, registry, screen, tui};
use anyhow::{anyhow, bail, Context, Result};
use clap::{Parser, Subcommand};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

const ID: &str = "The session: its id, the start of its id, or its name";

const TOP_HELP: &str = "\
Examples:
  clb                                  the full-screen list
  clb gui                              the page in your browser
  clb accounts                         the accounts and their usage
  clb accounts --all                   every Claude account on this Mac, shown in clb or not
  clb accounts add                     a new account: claude7 with its own config folder
  clb new -a claude3 -p ~/project      start a session in a folder
  clb folder add work ~/project        save that folder under the name `work`
  clb new -a claude3 -p work           start a session in the saved folder
  clb ls                               list the sessions
  clb send k3f9 fix the failing test   type a prompt and press Enter
  clb send k3f9 /compact               run a Claude command
  clb screen k3f9                      see the screen
  clb key k3f9 down enter              answer a dialog with keys
  clb choose k3f9 2                    pick the second choice of the open dialog
  clb answer k3f9 make it purple       answer Claude's question in your own words
  clb hints k3f9 /mo                   what Claude suggests for a /command or an @file
  clb attach k3f9                      open the real screen (F12 leaves it running)
  clb close k3f9                       end the Claude process
  clb rename k3f9 login work           give the session a name of your own
  clb resume login work                open an ended session again
  clb move k3f9 claude7                go on with a session's conversation under another account
  clb mode k3f9                        go to the next permission mode (auto, manual, accept edits, plan)
  clb model k3f9 sonnet                change the model of a running session

A session is named by its id (k3f9), the start of its id, or its name. By default the name is
the one Claude itself gives the session; `clb rename` changes it.
Every command has its own help: clb <command> --help
First time: clb init, then clb doctor.";

const NEW_HELP: &str = "\
Examples:
  clb new -a claude3 -p ~/project
  clb new -a claude3 -p work                a folder saved with `clb folder add work …`
  clb new -a claude3 -p work/api            the folder `api` inside the saved folder `work`
  clb new -a claude -p . --name api --attach
  clb new -a claude4 -p ~/project -- --model opus --permission-mode plan

  clb new -a claude3 -p work --continue     go on with the most recent Claude conversation there
  clb new -a claude3 -p work --pick         choose from Claude's list of earlier conversations there

  clb new -a api -p work --headless --prompt 'fix the failing test'
                                            a headless session (claude -p), with a first prompt
  clb new -a api -p work -- -p --model sonnet   the same: -p after -- asks for a headless session

A headless session runs Claude without its interactive window, as `claude -p` does, the way the
Agent SDK runs it: for a plan that pays only for that (an API credit that covers the Agent SDK and
`claude -p`). It is listed, sent prompts, answered, stopped, closed and resumed like any other;
its screen shows the prompts, Claude's text, the tools it uses and what each turn cost, and
permission prompts are answered with `clb choose` or `clb key`. `clb accounts headless <name>` makes
every session of an account headless, also those started from the page or the bot.

The folder can be any folder on this Mac. Something that starts with / ~ or . is a path;
otherwise the part before the first / is looked up among the saved names (`clb folder ls`).

The accounts are the ones `clb accounts` lists. You choose one every time; clb never picks one.
Everything after `--` is passed to claude as it is.";

const ACCOUNTS_HELP: &str = "\
Examples:
  clb accounts                         the accounts shown in clb, with their usage
  clb accounts --check                 … and whether each one is still logged in
  clb accounts --all                   every Claude or Codex account on this Mac with its
                                       shell command, folder and login (email and plan)
  clb accounts add                     a new account under the next free name (claude7): its own
                                       folder ~/.claude-account-7, the command `claude7` in your
                                       ~/.zshrc, and a place in clb
  clb accounts add --provider codex    a separate Codex home and command (codex2, codex3, …)
  clb accounts add work                … named `work`, in ~/.claude-account-work
  clb accounts add work --dir ~/x      … in a folder of your choice
  clb accounts auto-approve codex2 on  skip Codex approval prompts for new sessions (off to undo)
  clb accounts login claude7           log in to it (Claude's own login, in this terminal)
  clb accounts hide claude5            leave it out of clb: no card, not offered for new sessions
  clb accounts show claude5            show it again (also one clb does not have yet, from --all)
  clb accounts headless api on         start every session of `api` headless (claude -p): for a
                                       plan that pays only for that, such as an API credit
  clb accounts credit api 87.50        what the Console shows left of api's credit: clb counts
                                       down from it with what its sessions spend (off: forget it)
  clb accounts --rescan                add the logged-in accounts found since `clb init`

A new command is written between the lines `# >>> clb accounts >>>` and `# <<< clb accounts <<<`
at the end of ~/.zshrc (~/.bash_profile for bash); clb changes no other line, and keeps the file
as it was in ~/.clb. Open a new terminal to use it. Hiding an account changes nothing but clb's
config: its folder, login and running sessions stay as they are.";

const FOLDER_HELP: &str = "\
Examples:
  clb folder add work ~/Projects/work          save a folder under the name `work`
  clb folder add here                          save the folder you are in now as `here`
  clb folder ls                                the saved folders
  clb folder rm work                           forget the name (the folder itself is not touched)

  clb new -a claude3 -p work                   start a session in the saved folder
  clb new -a claude3 -p work/api               … or in a folder inside it

Saved folders are also offered in the full-screen list, on the page and in the Telegram bot.
A name is one word: letters, digits, - _ and . (Saving a name again points it at the new folder.)";

const ANSWER_HELP: &str = "\
Examples:
  clb screen k3f9                      see the question and its choices
  clb key k3f9 2                       pick choice 2
  clb answer k3f9 make it purple       write an answer of your own instead

When Claude asks a question it adds a choice called `Type something.` after its own choices.
`clb answer` picks that choice, types your text into it and presses Enter. It is refused for a
dialog that has no such choice (a permission prompt): answer those with `clb key`.";

const HINTS_HELP: &str = "\
Examples:
  clb hints k3f9 /            the commands Claude suggests first
  clb hints k3f9 / --more     further down the same list (up to 15)
  clb hints k3f9 /mo          the commands that start with /mo
  clb hints k3f9 @            files and folders of the session's folder
  clb hints k3f9 @src/ma      the paths that match

These are Claude's own suggestions, the ones its input box shows while you type: clb types the
word into the session's input box, reads the list above it, and takes the word out again.
Claude shows a few rows at a time (about five) and scrolls with the down arrow. Without --more
you get what it shows first; with --more clb presses the down arrow to read further. Typing
more letters narrows the list down.";

const CHOOSE_HELP: &str = "\
Examples:
  clb screen k3f9             see the dialog and its choices
  clb choose k3f9 2           pick the second choice

Picks a choice of the open dialog by its place in the list: 1 is the first. For a dialog with
numbered choices this presses that number. Some dialogs draw their choices without numbers
(the first one in a new folder: \"No, exit\" / \"Yes, I trust this folder\"); for those clb moves
the cursor to the choice, checks on the screen that it is there, and only then presses Enter.";

const RM_HELP: &str = "\
Examples:
  clb ls --all            the closed sessions are the ones with the state `ended`
  clb resume k3f9         open a closed session again
  clb rm k3f9             forget one closed session
  clb rm --ended          forget every closed session

A closed session is kept for 30 days, so that its last result can be read and it can be resumed.
Forgetting removes it from clb's lists. The conversation itself stays in Claude's own history.";

const MODE_HELP: &str = "\
Examples:
  clb mode k3f9            go to the next permission mode and say which one it is now
  clb mode k3f9 --show     only say which mode the session is in

This presses Shift+Tab in the session, as at the keyboard. Claude goes round its modes: auto,
manual (asks before each action), accept edits, plan. It is refused while a dialog is open.
To start a session in a mode: clb new … -- --permission-mode plan";

const MODEL_HELP: &str = "\
Examples:
  clb model k3f9           say which model the session runs on
  clb model k3f9 sonnet    change it (an alias such as opus, sonnet, haiku, or a full model name)
  clb send k3f9 /model     let Claude show its list of models on the session's screen

The change is made with Claude's own /model. Claude saves the model you choose as the default
for new sessions of that account. To use a model for one session only, start the session with
it instead: clb new … -- --model sonnet";

const RENAME_HELP: &str = "\
Examples:
  clb rename k3f9 login work     name the session `login work`
  clb rename k3f9                take your name away: show Claude's own name again

A session is listed under the name Claude itself gives it, until you give it one. A running
session is also renamed inside Claude (with Claude's own /rename), so Claude's list of
conversations and `claude --resume` know the same name. A name is one line, at most 60 characters.";

const MOVE_HELP: &str = "\
Examples:
  clb move k3f9 claude7              go on with this session under claude7
  clb move login work claude7        by its name (the last word is the account)
  clb move k3f9 claude7 --attach     and open it in this terminal

For a task that one account started and another should finish, for instance when the first
one has reached its limit. A running session is closed first (a turn that is running stops).
Claude's record of the conversation is copied into the other account's config folder, and the
session opens there with that conversation, in the same folder, with the same name and flags,
in its place in the list. The account it came from keeps its own copy.

Claude sees that the conversation was started by another account and asks once what to do;
clb leaves that question to you, on the session's screen (the page and the bot show it with
its choices):
  \"Copy to … and continue\", then \"Continue\"    it goes on under this account
                                              (clb choose <id> 3, then clb choose <id> 1)
  \"Exit Claude Code\"                          it is not moved: the session ends and stays
                                              with the account it came from
Then clb removes its own copy: Claude goes on in a copy of its own, under a new conversation id.
Moving it back later works the same way. A headless session cannot be moved: it has no screen
for Claude's question.";

const RESUME_HELP: &str = "\
Examples:
  clb resume login work          by the session's name
  clb resume k3f9 --attach       by its id, and open it in this terminal

The session comes back with the same Claude conversation, in the same folder, under the same
account, with the same name and the flags it was started with. Ended sessions are kept for 30
days (`clb ls --all`), about as long as Claude keeps a conversation.
For a conversation that was not started with clb, use `clb new … --continue` or `--pick`.";

const LS_HELP: &str = "\
Examples:
  clb ls            running sessions: id, account, state, age, folder, last result
  clb ls --all      also the sessions that have ended
  clb ls --others   also Claude sessions you started yourself in a terminal

States: starting, needs attention (usually the folder-trust question), idle, busy,
waiting: … (a dialog is open), error: …, ended.";

const ATTACH_HELP: &str = "\
You see and use the session exactly as if you had started claude here.
F12 or Ctrl+\\ leaves the session running and brings you back.

Example:
  clb attach k3f9";

const SEND_HELP: &str = "\
Examples:
  clb send k3f9 fix the failing test
  clb send k3f9 /compact
  clb send k3f9 '!git status'
  cat prompt.txt | clb send k3f9
  clb send k3f9 --now stop, use the other file     while Claude is working: not queued, sent now

The text is typed into the session and Enter is pressed, as at the keyboard. While Claude is
busy the CLI queues it and Claude takes it after the running step. With --now it is sent with
Claude's own `send now` keys (Ctrl+X Ctrl+S) instead: Claude takes it, and anything queued
before, right away. `clb key <id> now` presses only those keys, for what is queued already.
While a dialog is open (or the session is still starting) nothing is typed and the exit code
is 2: look with `clb screen`, answer with `clb key`, or pass --force.";

const USAGE_HELP: &str = "\
Examples:
  clb usage k3f9

  Current week (all models)     77%   Resets Dec 5 at 1pm (Europe/London)
  Current week (Fable)          97%   Resets Dec 5 at 1pm (Europe/London)

Claude reports the 5-hour and the 7-day limit to its status line; `clb accounts` shows those.
The limit for the Fable models alone is only on Claude's own /usage screen. This command opens
/usage in the session, reads the bars, and closes it again with Esc. It needs a session that
waits for a prompt. What was read is kept for the session's account (with the time): the page
shows the Fable limit as a third ring on that account's card, and the 5-hour and weekly numbers
where they are newer than what the status line last said.

An account that pays per use (an API key or a Console login, run headless) has no limits on
that screen, only what one session cost. For such an account (or one of its sessions) this
command says what all its sessions spent, as Claude reported it after each turn, and what is
left of its credit when `clb accounts credit` was told what the Console showed.";

const HW_HELP: &str = "\
Examples:
  clb hw

  Mac      CPU  27% (load 3.2 of 12)   RAM  61% (9.4 of 24 GB free)   GPU 15%
  devbox   CPU 100% (load 41.5 of 32)  RAM  45% (35.0 of 64 GB free)  GPU 3% (0.3 of 24 GB)

CPU is the load of the last minute against the number of CPU threads. This Mac is read with
sysctl, vm_stat and ioreg. A second machine (a build server, a shared dev PC) is shown when
`remote_host` in the config names it: it is asked over ssh with one short read-only command.
The page shows the same in its top line.";

const WS_HELP: &str = "\
Examples:
  clb ws                       the workspaces, with how many sessions run in each
  clb ls -w shop               only the sessions of the workspace `shop`
  clb ws group review k3f9 a1b2    put two sessions into a group of your own, `review`
  clb ws ungroup k3f9          take a session out of its group, back to its folder's workspace
  clb ws rename review checks  rename a group
  clb ws drop review           remove a group (its sessions go back to their folders)

A workspace is a folder that sessions run in: all sessions started in the same folder belong
to one workspace. It is named after the folder, or after the name the folder was saved under
(`clb folder add`). Nothing is stored for it; it is there while a session of it is.

A group is a workspace of your own: put any sessions into it, from any folders. A session in a
group belongs to that group only, until it is taken out again; a resumed session stays in it.
Groups are kept until you drop them, also when they are empty. The page and the Telegram bot
switch between workspaces to show one folder's or one group's sessions at a time; on the page,
a session is put into a group by dragging it onto the group.";

const SUGGEST_HELP: &str = "\
Examples:
  clb suggest k3f9                 print the prompt Claude suggests next, if it shows one
  clb send k3f9 \"$(clb suggest k3f9)\"

After a turn Claude often shows a suggested next prompt, dimmed, in its empty input box. No
hook reports it, so clb reads it off the screen. It appears some seconds after the turn ends,
and only while the session waits for a prompt. The exit code is 1 when there is none.";

const KEY_HELP: &str = "\
Keys: 1-9  up down left right  enter  esc  tab  stab (Shift+Tab)  space  bs (Backspace)  pgup pgdn
      top bottom (Ctrl+Home, Ctrl+End)  now (Ctrl+X Ctrl+S: send what is queued right away)

Examples:
  clb key k3f9 1             pick option 1 in a dialog
  clb key k3f9 down enter    move down, then confirm
  clb key k3f9 esc           decline a dialog
  clb key k3f9 now           Claude takes the queued messages now, not after the running step
  clb key k3f9 pgup          scroll up in a session that runs in Claude's full-screen mode";

const SCREEN_HELP: &str = "\
Examples:
  clb screen k3f9
  clb screen k3f9 --history 200       with the 200 lines before it
  clb screen k3f9 --history 20000     the whole conversation, as far as the terminal kept it

Sessions are started in Claude's classic screen mode (`scrollback = true` in the config), where
everything Claude printed stays in the terminal's scrollback, so --history reaches all of it.
A session in Claude's full-screen mode keeps the conversation inside Claude and the terminal
has no earlier lines: scroll it with `clb key <id> pgup` / `pgdn` / `top` / `bottom`.";

const CLOSE_HELP: &str = "\
Examples:
  clb close k3f9
  clb close --all

The CLI is asked to leave first, so it can save. If it does not, it is stopped. The command
checks that the process is really gone. An ended session is kept for 30 days: its last result
can still be read (`clb result`) and it can be opened again (`clb resume`).";

const GUI_HELP: &str = "\
Examples:
  clb gui            serve the page and open it; Ctrl+C stops it
  clb gui -d         keep it running in the background
  clb gui --stop     stop serving it
  clb gui --no-open  only print the link

The page is served on 127.0.0.1 only and needs the key in the link this command opens. A new
key is made each time it starts, so open the page with this command, not from a bookmark.
The page has its own Help button.";

const SERVE_HELP: &str = "\
Before the first time:
  1. Create a bot with @BotFather in Telegram and copy its token.
  2. Put the token in ~/.clb/config.toml under [telegram].
  3. Run `clb pair` and send the code it prints to your bot.

Examples:
  clb serve       run the bot here; Ctrl+C stops it
  clb serve -d    keep it running in the background (`clb stop` ends it)

In Telegram, /menu shows everything the bot can do.";

const PAIR_HELP: &str = "\
clb prints a code. Send that code to your bot in Telegram within 5 minutes. The chat that sends
it becomes the only chat the bot listens to. Run it again to pair a different chat.";

#[derive(Parser)]
#[command(
    name = "clb",
    version,
    about = "Run and control Claude Code and Codex CLI sessions on this Mac: from the terminal, a full-screen list, a page in your browser, and a private Telegram bot",
    after_help = TOP_HELP
)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create ~/.clb and its config file, with the logged-in accounts found on this Mac
    Init {
        /// Write the config file again even if it exists
        #[arg(long)]
        force: bool,
    },
    /// Check that everything clb needs is in place
    Doctor,
    /// The accounts and their usage; add one, log in, show or hide one in clb
    #[command(after_help = ACCOUNTS_HELP, args_conflicts_with_subcommands = true)]
    Accounts {
        #[command(subcommand)]
        action: Option<AccountCmd>,
        /// Also ask the CLI whether each account is logged in
        #[arg(long)]
        check: bool,
        /// Look for logged-in accounts that are not in the config yet, and add them
        #[arg(long)]
        rescan: bool,
        /// Every Claude or Codex account on this Mac, shown in clb or not, with its command, folder and login
        #[arg(long)]
        all: bool,
    },
    /// Start a Claude or Codex session in a folder, under an account
    #[command(after_help = NEW_HELP)]
    New {
        /// The account to run under (a name from `clb accounts`)
        #[arg(short, long)]
        account: String,
        /// The folder to start in: a path, a saved folder's name, or name/folder-inside-it
        #[arg(short, long, default_value = ".")]
        path: String,
        /// A name for the session (default: the folder's name)
        #[arg(short, long)]
        name: Option<String>,
        /// Open the session in this terminal right away
        #[arg(long)]
        attach: bool,
        /// Go on with the most recent Claude conversation in that folder
        #[arg(long = "continue", conflicts_with = "pick")]
        continue_last: bool,
        /// Let Claude show its list of earlier conversations in that folder, to pick one
        #[arg(long)]
        pick: bool,
        /// Run Claude headless (claude -p), for a plan that pays only for that
        #[arg(long)]
        headless: bool,
        /// A first prompt for a headless session, sent as soon as it runs
        #[arg(long, value_name = "TEXT")]
        prompt: Option<String>,
        /// Flags for claude itself, after `--`
        #[arg(last = true)]
        claude_args: Vec<String>,
    },
    /// List the sessions
    #[command(after_help = LS_HELP)]
    Ls {
        /// Include sessions that have ended
        #[arg(short, long)]
        all: bool,
        /// Only the sessions of one workspace (a name from `clb ws`, or its folder)
        #[arg(short, long, value_name = "WORKSPACE")]
        workspace: Option<String>,
        /// Also show Claude sessions that were not started by clb (read only)
        #[arg(long)]
        others: bool,
    },
    /// List the workspaces: the folders that sessions run in, and your own groups of sessions
    #[command(after_help = WS_HELP)]
    Ws {
        #[command(subcommand)]
        action: Option<WsCmd>,
    },
    /// How busy this Mac (and a second machine) is: CPU, memory and GPU
    #[command(after_help = HW_HELP)]
    Hw,
    /// Read the limits from Claude's own /usage screen in a session (the Fable weekly limit is only there)
    #[command(after_help = USAGE_HELP)]
    Usage {
        #[arg(help = ID)]
        id: String,
    },
    /// Open a session's real screen in this terminal (F12 or Ctrl+\ to leave it running)
    #[command(after_help = ATTACH_HELP)]
    Attach {
        #[arg(help = ID)]
        id: String,
    },
    /// Type text into a session and press Enter (reads stdin when no text is given)
    #[command(after_help = SEND_HELP)]
    Send {
        #[arg(help = ID)]
        id: String,
        /// The text to type; several words are joined with spaces
        text: Vec<String>,
        /// Send even if a dialog seems to be open
        #[arg(long)]
        force: bool,
        /// While Claude is working: send it right away (Ctrl+X Ctrl+S) instead of queueing it
        #[arg(long)]
        now: bool,
    },
    /// Print the next prompt Claude suggests for a session, if it shows one
    #[command(after_help = SUGGEST_HELP)]
    Suggest {
        #[arg(help = ID)]
        id: String,
    },
    /// Press keys in a session, for example to answer a dialog
    #[command(after_help = KEY_HELP)]
    Key {
        #[arg(help = ID)]
        id: String,
        /// One or more keys, pressed in this order
        keys: Vec<String>,
    },
    /// Print a session's screen
    #[command(after_help = SCREEN_HELP)]
    Screen {
        #[arg(help = ID)]
        id: String,
        /// Include this many earlier lines
        #[arg(long, default_value_t = 0)]
        history: u32,
    },
    /// Print a session's last result in full
    Result {
        #[arg(help = ID)]
        id: String,
    },
    /// Stop the running turn (Esc)
    Cancel {
        #[arg(help = ID)]
        id: String,
    },
    /// Close a session: the Claude process ends
    #[command(after_help = CLOSE_HELP)]
    Close {
        #[arg(help = ID)]
        id: Option<String>,
        /// Close every session
        #[arg(long)]
        all: bool,
    },
    /// Forget a closed session (its record and last result are removed)
    #[command(after_help = RM_HELP)]
    Rm {
        #[arg(help = ID)]
        id: Option<String>,
        /// Forget every closed session
        #[arg(long)]
        ended: bool,
    },
    /// Answer a question in your own words (the question's `Type something.` choice)
    #[command(after_help = ANSWER_HELP)]
    Answer {
        #[arg(help = ID)]
        id: String,
        /// Your answer; several words are joined with spaces (reads stdin when none is given)
        text: Vec<String>,
    },
    /// Show what Claude suggests for a /command or an @file that is being typed
    #[command(after_help = HINTS_HELP)]
    Hints {
        #[arg(help = ID)]
        id: String,
        /// One word that starts with / or @
        word: String,
        /// Read further down Claude's list (it shows about five rows at a time)
        #[arg(long)]
        more: bool,
    },
    /// Pick a choice of the open dialog by its place in the list (1 = the first)
    #[command(after_help = CHOOSE_HELP)]
    Choose {
        #[arg(help = ID)]
        id: String,
        /// Which choice, counted from the top: 1, 2, 3, …
        number: usize,
    },
    /// Go to the next permission mode of a session (Shift+Tab), or show the mode it is in
    #[command(after_help = MODE_HELP)]
    Mode {
        #[arg(help = ID)]
        id: String,
        /// Only show the mode; change nothing
        #[arg(long)]
        show: bool,
    },
    /// Show or change the model of a running session
    #[command(after_help = MODEL_HELP)]
    Model {
        #[arg(help = ID)]
        id: String,
        /// The model to change to (no name: show the current one)
        name: Option<String>,
    },
    /// Give a session a name of your own (no name: show Claude's own name again)
    #[command(after_help = RENAME_HELP)]
    Rename {
        #[arg(help = ID)]
        id: String,
        /// The new name; several words are joined with spaces
        name: Vec<String>,
    },
    /// Open an ended session again, with the same conversation, folder, account and name
    #[command(after_help = RESUME_HELP)]
    Resume {
        /// The ended session: its id, the start of its id, or its name (several words are joined)
        session: Vec<String>,
        /// Open the session in this terminal right away
        #[arg(long)]
        attach: bool,
    },
    /// Go on with a session's conversation under another account
    #[command(after_help = MOVE_HELP)]
    Move {
        /// The session (its id, the start of its id, or its name), then the account to go on under
        #[arg(required = true, num_args = 2.., value_names = ["SESSION", "ACCOUNT"])]
        words: Vec<String>,
        /// Open the session in this terminal right away
        #[arg(long)]
        attach: bool,
    },
    /// Folders saved under a name, to start sessions in them without typing the path
    #[command(alias = "folders", after_help = FOLDER_HELP)]
    Folder {
        #[command(subcommand)]
        action: Option<FolderCmd>,
    },
    /// The full-screen list (the same as `clb` with no command)
    Ui,
    /// Open clb's page in your browser (served only on this Mac)
    #[command(after_help = GUI_HELP)]
    Gui {
        /// Keep serving the page in the background
        #[arg(short, long)]
        detach: bool,
        /// Stop serving the page
        #[arg(long)]
        stop: bool,
        /// Print the link without opening the browser
        #[arg(long)]
        no_open: bool,
        /// The port on 127.0.0.1 (0 = any free port)
        #[arg(long, default_value_t = 0)]
        port: u16,
    },
    /// Run the Telegram bot
    #[command(after_help = SERVE_HELP)]
    Serve {
        /// Keep the bot running in the background
        #[arg(short, long)]
        detach: bool,
    },
    /// Stop a bot started with `clb serve -d`
    Stop,
    /// Connect the bot to your Telegram chat (one time)
    #[command(after_help = PAIR_HELP)]
    Pair,
    /// Freeze the Telegram bot until `clb unlock`
    Lock,
    /// Let the Telegram bot work again
    Unlock,
    #[command(hide = true)]
    Hook {
        event: String,
        #[arg(long)]
        dir: PathBuf,
    },
    /// What a headless session's pane runs: claude -p, and clb's side of talking to it
    #[command(hide = true)]
    Headless {
        #[arg(long)]
        dir: PathBuf,
        #[arg(last = true)]
        argv: Vec<String>,
    },
}

#[derive(Subcommand)]
enum AccountCmd {
    /// A new account: its own config folder, a shell command for it (claude7 …) and a place in clb
    Add {
        /// Its name, which is also its shell command (default: the next free claudeN)
        name: Option<String>,
        /// CLI to use for login and sessions
        #[arg(long, alias = "type", value_enum, default_value = "claude")]
        provider: crate::config::Provider,
        /// Its config folder (default: ~/.claude-account-N for claudeN, ~/.claude-account-<name> otherwise)
        #[arg(long, value_name = "FOLDER")]
        dir: Option<String>,
        /// Do not write a shell command for it
        #[arg(long)]
        no_command: bool,
    },
    /// Log in to an account: the provider's login command, in this terminal
    Login {
        /// The account (a name from `clb accounts --all`)
        name: String,
    },
    /// Show an account in clb again (also one on this Mac that clb does not have yet)
    Show {
        /// The account (a name from `clb accounts --all`)
        name: String,
    },
    /// Leave an account out of clb: no card, not offered for new sessions (running ones go on)
    Hide {
        /// The account (a name from `clb accounts`)
        name: String,
    },
    /// Skip command approval prompts for new Codex sessions, keeping the configured sandbox
    AutoApprove {
        /// The Codex account (a name from `clb accounts`)
        name: String,
        /// Omit to show the current setting
        #[arg(value_parser = ["on", "off"])]
        state: Option<String>,
    },
    /// Start every session of an account headless (claude -p), or interactive again
    Headless {
        /// The account (a name from `clb accounts`)
        name: String,
        /// on or off (nothing: say how it is now)
        state: Option<String>,
    },
    /// What an API account spent in clb, and what is left of its credit (say what the Console shows)
    Credit {
        /// The account (a name from `clb accounts`)
        name: String,
        /// Dollars left now, as the Console shows it (87.50), or off (nothing: say how it is now)
        amount: Option<String>,
    },
}

#[derive(Subcommand)]
enum WsCmd {
    /// Put sessions into a group of your own (it is made when there is none by that name)
    Group {
        /// The group's name
        group: String,
        /// The sessions (ids or names)
        #[arg(required = true)]
        sessions: Vec<String>,
    },
    /// Take sessions out of their group: back to their folder's workspace
    Ungroup {
        /// The sessions (ids or names)
        #[arg(required = true)]
        sessions: Vec<String>,
    },
    /// Give a group another name
    Rename {
        /// The group (its name or its handle)
        group: String,
        /// Its new name
        name: String,
    },
    /// Remove a group; its sessions go back to their folders' workspaces
    Drop {
        /// The group (its name or its handle)
        group: String,
    },
}

#[derive(Subcommand)]
enum FolderCmd {
    /// Save a folder under a name
    Add {
        /// The name: one word of letters, digits, - _ and .
        name: String,
        /// The folder (default: the folder you are in)
        path: Option<String>,
    },
    /// Forget a saved name (the folder itself is not touched)
    Rm {
        /// The saved name
        name: String,
    },
    /// List the saved folders
    Ls,
}

pub fn main() -> i32 {
    match run(Cli::parse()) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("clb: {e:#}");
            1
        }
    }
}

fn run(cli: Cli) -> Result<i32> {
    let cmd = cli.cmd.unwrap_or(Cmd::Ui);
    // For the commands that only print: end quietly when the reader goes away (`clb ls | head`).
    // The bot and the full-screen list keep the default, so a closed connection cannot end them.
    if !matches!(cmd, Cmd::Serve { .. } | Cmd::Gui { .. } | Cmd::Ui | Cmd::Pair | Cmd::Hook { .. } | Cmd::Headless { .. }) {
        unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    }
    // These two must work before a config exists (and the hook must stay fast).
    match &cmd {
        Cmd::Hook { event, dir } => return Ok(hook::run(event, dir)),
        Cmd::Headless { dir, argv } => return Ok(headless::run(dir, argv)),
        Cmd::Init { force } => return init(*force),
        _ => {}
    }
    let ctx = Ctx::load()?;
    ctx.tmux().ensure_conf()?;
    match cmd {
        Cmd::Hook { .. } | Cmd::Headless { .. } | Cmd::Init { .. } => unreachable!(),
        Cmd::Doctor => Ok(doctor::run(&ctx)),
        Cmd::Accounts { action: Some(action), .. } => accounts_command(&ctx, action),
        Cmd::Accounts { all: true, .. } => {
            print_all_accounts(&ctx);
            Ok(0)
        }
        Cmd::Accounts { check, rescan, .. } => {
            let ctx = if rescan {
                let added = accounts::rescan(&ctx)?;
                if added.is_empty() {
                    println!("no new logged-in account was found\n");
                }
                for a in &added {
                    println!("added {} ({})", a.name, short_path(Path::new(&a.config_dir)));
                }
                if !added.is_empty() {
                    println!();
                }
                Ctx::load()?
            } else {
                ctx
            };
            let now = now_secs();
            for a in ctx.cfg.shown() {
                let u = crate::limits::usage_of(&ctx, a, now);
                let login = if check {
                    match accounts::logged_in(&ctx.cfg, a) {
                        Some(true) => "  logged in",
                        Some(false) => "  NOT logged in",
                        None => "  login not checked",
                    }
                } else {
                    ""
                };
                let kind = if a.provider == crate::config::Provider::Codex { if a.auto_approve { "  Codex (auto-approve)" } else { "  Codex" } } else if a.headless { "  headless" } else { "" };
                // An account that pays per use: what it spent (and has left), not limits.
                let numbers = if a.headless && u.five_hour.is_none() && u.seven_day.is_none() { crate::credit::spent(&ctx, &a.name).line() } else { u.line(now) };
                println!("{:<10} {}{}{}", a.name, numbers, login, kind);
            }
            if ctx.cfg.shown().next().is_none() {
                println!("no accounts are shown in clb (`clb accounts --all` lists every account on this Mac)");
            }
            let hidden: Vec<String> = accounts::all(&ctx.cfg).into_iter().filter(|f| !f.shown()).map(|f| f.name).collect();
            if !hidden.is_empty() {
                println!("\nnot shown: {} (`clb accounts --all` lists every account; `clb accounts show <name>`)", hidden.join(", "));
            }
            Ok(0)
        }
        Cmd::New { account, path, name, attach, continue_last, pick, headless, prompt, mut claude_args } => {
            claude_args.extend(launch::conversation_flags(if continue_last { "continue" } else if pick { "pick" } else { "new" })?);
            let meta = launch::launch(
                &ctx,
                launch::NewSession {
                    account: &account,
                    path: &path,
                    name: name.as_deref(),
                    claude_args: &claude_args,
                    origin: "local",
                    allow_risky: true,
                    headless,
                    prompt: prompt.as_deref(),
                },
            )?;
            let kind = if meta.headless { " (headless)" } else { "" };
            println!("started {}{kind} in {}", meta.tag(), short_path(Path::new(&meta.cwd)));
            if attach {
                return attach_session(&ctx, &meta.id);
            }
            println!("open it with: clb attach {}", meta.id);
            Ok(0)
        }
        Cmd::Usage { id } => {
            // An account by name, or a session of one, that pays per use: what it spent.
            let api = ctx.cfg.accounts.iter().find(|a| a.name == id && a.headless).map(|a| a.name.clone());
            let id = match api {
                Some(account) => {
                    println!("{account}: {}", crate::credit::spent(&ctx, &account).line());
                    return Ok(0);
                }
                None => registry::resolve(&ctx, &id)?,
            };
            let view = registry::get(&ctx, &id)?;
            if view.meta.headless {
                println!("{}: {}", view.meta.account, crate::credit::spent(&ctx, &view.meta.account).line());
                return Ok(0);
            }
            for bar in crate::limits::read(&ctx, &id, "local")? {
                println!("{:<28} {:>3.0}%   {}", bar.label, bar.pct, bar.resets);
            }
            Ok(0)
        }
        Cmd::Hw => {
            for machine in crate::hardware::both(&ctx) {
                println!("{}", machine.line());
            }
            Ok(0)
        }
        Cmd::Ws { action: Some(action) } => ws_command(&ctx, action),
        Cmd::Ws { action: None } => {
            let spaces = crate::workspace::list(&ctx, &registry::list(&ctx, true));
            if spaces.is_empty() {
                println!("no workspaces yet: a workspace is a folder that a session runs in");
                return Ok(0);
            }
            println!("{:<20} {:<5} {:<8} {:<8} {:<7} {}", "WORKSPACE", "OPEN", "WORKING", "WAITING", "CLOSED", "FOLDER");
            for w in spaces {
                let folder = if w.group { "(your group)".to_string() } else { short_path(Path::new(&w.path)) };
                println!("{:<20} {:<5} {:<8} {:<8} {:<7} {}", one_line(&w.name, 20), w.open, w.working, w.waiting, w.closed, folder);
            }
            Ok(0)
        }
        Cmd::Ls { all, others, workspace } => {
            registry::prune(&ctx);
            let mut views = registry::list(&ctx, all);
            if let Some(wanted) = workspace {
                let spaces = crate::workspace::list(&ctx, &registry::list(&ctx, true));
                let Some(space) = crate::workspace::find(&spaces, &wanted) else {
                    bail!("no workspace matches {wanted:?} (see `clb ws`)");
                };
                views.retain(|v| space.has(v));
            }
            print_sessions(&views);
            if others {
                let found = agents::others(&ctx, &views);
                if !found.is_empty() {
                    println!("\nNot started by clb (read only):");
                    for (account, a) in found {
                        println!("  {:<10} {:<8} pid {:<7} {}", account, a.status, a.pid, short_path(Path::new(&a.cwd)));
                    }
                }
            }
            Ok(0)
        }
        Cmd::Attach { id } => {
            let id = registry::resolve(&ctx, &id)?;
            attach_session(&ctx, &id)
        }
        Cmd::Suggest { id } => {
            let id = registry::resolve(&ctx, &id)?;
            match screen::suggested(&ctx, &registry::get(&ctx, &id)?) {
                Some(text) => {
                    println!("{text}");
                    Ok(0)
                }
                None => {
                    eprintln!("clb: Claude shows no suggestion in {id} now");
                    Ok(1)
                }
            }
        }
        Cmd::Send { id, text, force, now } => {
            let id = registry::resolve(&ctx, &id)?;
            let mut text = text.join(" ");
            if text.is_empty() {
                std::io::stdin().read_to_string(&mut text)?;
            }
            let sent = if now { input::send_text_now(&ctx, &id, &text, "local", force) } else { input::send_text(&ctx, &id, &text, "local", force) };
            match sent {
                Ok(sent) => {
                    if sent.queued {
                        println!("queued: Claude is busy and takes it after the current step");
                    } else if sent.confirmed == Some(false) {
                        println!("typed, but the CLI did not report it as sent yet; check `clb screen {id}`");
                    } else {
                        println!("sent");
                    }
                    Ok(0)
                }
                Err(e) if e.downcast_ref::<input::DialogOpen>().is_some() => {
                    eprintln!("clb: not sent: {e}");
                    eprintln!("     see it with `clb screen {id}`, answer with `clb key {id} <key>`, or use --force");
                    Ok(2)
                }
                Err(e) => Err(e),
            }
        }
        Cmd::Key { id, keys } => {
            let id = registry::resolve(&ctx, &id)?;
            if keys.is_empty() {
                bail!("which key? (1-9, up, down, left, right, enter, esc, tab, stab, space, bs, pgup, pgdn, top, bottom, now)");
            }
            let parsed: Vec<Key> = keys
                .iter()
                .map(|k| Key::parse(k).ok_or_else(|| anyhow!("{k:?} is not a key clb can press")))
                .collect::<Result<_>>()?;
            for key in parsed {
                input::send_key(&ctx, &id, key, "local")?;
                sleep_ms(80);
            }
            Ok(0)
        }
        Cmd::Screen { id, history } => {
            let id = registry::resolve(&ctx, &id)?;
            let view = registry::get(&ctx, &id)?;
            if !ctx.tmux().has_session(&view.meta.tmux_name()) {
                bail!("session {id} has ended; its last result is in `clb result {id}`");
            }
            println!("{}", screen::snapshot(&ctx, &view.meta.tmux_name(), history)?);
            Ok(0)
        }
        Cmd::Result { id } => {
            let id = registry::resolve(&ctx, &id)?;
            match registry::get(&ctx, &id)?.last_result {
                Some(text) => println!("{text}"),
                None => println!("(no result yet)"),
            }
            Ok(0)
        }
        Cmd::Cancel { id } => {
            let id = registry::resolve(&ctx, &id)?;
            if input::cancel(&ctx, &id, "local")? {
                println!("stopped the running turn");
            } else {
                println!("nothing is running in {id}");
            }
            Ok(0)
        }
        Cmd::Close { id, all } => {
            let ids: Vec<String> = match (id, all) {
                (Some(id), false) => vec![registry::resolve(&ctx, &id)?],
                (None, true) => registry::list(&ctx, false).into_iter().map(|v| v.meta.id).collect(),
                _ => bail!("give one session id, or --all"),
            };
            let mut code = 0;
            for id in ids {
                let done = close::close(&ctx, &id, "local")?;
                if !done.gone {
                    println!("{id}: the process is STILL running");
                    code = 1;
                } else if !done.was_running {
                    println!("{id}: was not running");
                } else if done.forced {
                    println!("{id}: closed (it did not leave by itself and was stopped)");
                } else {
                    println!("{id}: closed");
                }
            }
            Ok(code)
        }
        Cmd::Rm { id, ended } => {
            match (id, ended) {
                (Some(id), false) => {
                    let id = registry::resolve(&ctx, &id)?;
                    registry::forget(&ctx, &id)?;
                    println!("forgot {id}");
                }
                (None, true) => match registry::forget_ended(&ctx) {
                    0 => println!("there is no closed session to forget"),
                    1 => println!("forgot 1 closed session"),
                    n => println!("forgot {n} closed sessions"),
                },
                _ => bail!("give one session id, or --ended for every closed session"),
            }
            Ok(0)
        }
        Cmd::Answer { id, text } => {
            let id = registry::resolve(&ctx, &id)?;
            let mut text = text.join(" ");
            if text.is_empty() {
                std::io::stdin().read_to_string(&mut text)?;
            }
            match input::answer(&ctx, &id, &text, "local") {
                Ok(()) => {
                    println!("answered");
                    Ok(0)
                }
                Err(e) if e.downcast_ref::<input::DialogOpen>().is_some() => {
                    eprintln!("clb: not answered: {e}");
                    Ok(2)
                }
                Err(e) => Err(e),
            }
        }
        Cmd::Choose { id, number } => {
            let id = registry::resolve(&ctx, &id)?;
            let label = input::choose(&ctx, &id, number, None, "local")?;
            println!("picked: {label}");
            Ok(0)
        }
        Cmd::Hints { id, word, more } => {
            let id = registry::resolve(&ctx, &id)?;
            match hints::fetch(&ctx, &id, &word, "local", more) {
                Ok(found) => {
                    if found.is_empty() {
                        println!("(Claude suggests nothing for {word})");
                    }
                    let width = found.iter().map(|h| h.value.chars().count()).max().unwrap_or(0);
                    for h in found {
                        let pad = " ".repeat(width - h.value.chars().count());
                        println!("{}{pad}  {}", h.value, h.description);
                    }
                    Ok(0)
                }
                Err(e) if e.downcast_ref::<input::DialogOpen>().is_some() => {
                    eprintln!("clb: no hints: {e}");
                    Ok(2)
                }
                Err(e) => Err(e),
            }
        }
        Cmd::Mode { id, show } => {
            let id = registry::resolve(&ctx, &id)?;
            if show {
                let view = registry::get(&ctx, &id)?;
                println!("{}", control::mode(&ctx, &view).unwrap_or_else(|| "not known yet".to_string()));
                return Ok(0);
            }
            match control::next_mode(&ctx, &id, "local") {
                Ok(mode) => {
                    println!("{id} is now in: {mode}");
                    Ok(0)
                }
                Err(e) if e.downcast_ref::<input::DialogOpen>().is_some() => {
                    eprintln!("clb: not changed: {e}");
                    Ok(2)
                }
                Err(e) => Err(e),
            }
        }
        Cmd::Model { id, name } => {
            let id = registry::resolve(&ctx, &id)?;
            match name {
                None => {
                    let view = registry::get(&ctx, &id)?;
                    println!("{}", view.model.unwrap_or_else(|| "not known yet".to_string()));
                    Ok(0)
                }
                Some(name) => match control::set_model(&ctx, &id, Some(&name), "local") {
                    Ok(sent) if registry::get(&ctx, &id).map_or(false, |v| v.meta.headless) => {
                        let now = registry::get(&ctx, &id)?.model.unwrap_or_else(|| name.clone());
                        let _ = sent;
                        println!("{id} runs on {now} now (for this session only)");
                        Ok(0)
                    }
                    Ok(sent) => {
                        println!("{}", if sent.queued { "Claude is busy; the model changes after the current turn" } else { "asked Claude to change the model" });
                        println!("note: Claude saves this as the default model for new sessions of that account");
                        Ok(0)
                    }
                    Err(e) if e.downcast_ref::<input::DialogOpen>().is_some() => {
                        eprintln!("clb: not changed: {e}");
                        Ok(2)
                    }
                    Err(e) => Err(e),
                },
            }
        }
        Cmd::Rename { id, name } => {
            let id = registry::resolve(&ctx, &id)?;
            let done = naming::rename(&ctx, &id, &name.join(" "), "local")?;
            if name.is_empty() {
                println!("{id} is shown under its automatic name again: {}", done.name);
            } else {
                println!("{id} is now named: {}", done.name);
            }
            if let Some(note) = done.note {
                println!("note: {note}");
            }
            Ok(0)
        }
        Cmd::Resume { session, attach } => {
            if session.is_empty() {
                bail!("which session? Give its id or its name (see `clb ls --all`)");
            }
            let id = registry::resolve(&ctx, &session.join(" "))?;
            let meta = launch::resume(&ctx, &id, "local", true)?;
            let view = registry::get(&ctx, &meta.id)?;
            println!("resumed as {} in {}", view.tag(), short_path(Path::new(&meta.cwd)));
            if attach {
                return attach_session(&ctx, &meta.id);
            }
            println!("open it with: clb attach {}", meta.id);
            Ok(0)
        }
        Cmd::Move { words, attach } => {
            let (account, session) = words.split_last().expect("clap asks for two words at least");
            let id = registry::resolve(&ctx, &session.join(" "))?;
            let moved = crate::transfer::move_to(&ctx, &id, account, "local", true)?;
            let view = registry::get(&ctx, &moved.meta.id)?;
            println!("moved as {} in {}", view.tag(), short_path(Path::new(&moved.meta.cwd)));
            println!("from {}{}", moved.from, if moved.was_running { "; it was closed first" } else { "" });
            if moved.asks {
                println!("{}", crate::transfer::question_note(&moved.meta.id));
            }
            if attach {
                return attach_session(&ctx, &moved.meta.id);
            }
            println!("open it with: clb attach {}", moved.meta.id);
            Ok(0)
        }
        Cmd::Folder { action } => match action.unwrap_or(FolderCmd::Ls) {
            FolderCmd::Add { name, path } => {
                let (saved, existed) = folders::add(&ctx, &name, path.as_deref().unwrap_or("."))?;
                println!("{} {} → {}", if existed { "updated" } else { "saved" }, saved.name, short_path(Path::new(&saved.path)));
                println!("start a session there with: clb new -a <account> -p {}", saved.name);
                Ok(0)
            }
            FolderCmd::Rm { name } => {
                let removed = folders::remove(&ctx, &name)?;
                println!("forgot {} (the folder {} is not touched)", removed.name, short_path(Path::new(&removed.path)));
                Ok(0)
            }
            FolderCmd::Ls => {
                let saved = folders::load(&ctx);
                if saved.is_empty() {
                    println!("no folder is saved yet (save one with `clb folder add <name> <path>`)");
                }
                let width = saved.iter().map(|f| f.name.chars().count()).max().unwrap_or(0);
                for f in saved {
                    let missing = if Path::new(&f.path).is_dir() { "" } else { "   (this folder no longer exists)" };
                    let pad = " ".repeat(width - f.name.chars().count());
                    println!("{}{pad}  {}{missing}", f.name, short_path(Path::new(&f.path)));
                }
                Ok(0)
            }
        },
        Cmd::Ui => {
            registry::prune(&ctx);
            tui::run(&ctx)
        }
        Cmd::Gui { detach, stop, no_open, port } => {
            registry::prune(&ctx);
            gui::run(ctx, gui::Options { detach, stop, no_open, port })
        }
        Cmd::Serve { detach: false } => {
            registry::prune(&ctx);
            daemon::serve(ctx)
        }
        Cmd::Serve { detach: true } => {
            if daemon::start_service(&ctx)? {
                println!("the bot is running in the background (`clb stop` ends it)");
            } else {
                println!("the bot is already running in the background (`clb stop` ends it)");
            }
            Ok(0)
        }
        Cmd::Stop => {
            if daemon::stop_service(&ctx)? {
                println!("the bot is stopped");
            } else {
                println!("no bot was running in the background");
            }
            Ok(0)
        }
        Cmd::Pair => daemon::pair(&ctx),
        Cmd::Lock => {
            std::fs::write(ctx.paths.lock_flag(), format!("{}\n", now_secs()))?;
            println!("the Telegram bot is frozen until `clb unlock`");
            Ok(0)
        }
        Cmd::Unlock => {
            let _ = std::fs::remove_file(ctx.paths.lock_flag());
            println!("the Telegram bot works again");
            Ok(0)
        }
    }
}

fn init(force: bool) -> Result<i32> {
    let paths = Paths::new();
    paths.ensure()?;
    if paths.config().exists() && !force {
        println!("{} already exists (use --force to write it again)", paths.config().display());
        return Ok(0);
    }
    let defaults: Config = toml::from_str("").context("default config")?;
    let mut kept = Vec::new();
    println!("Claude and Codex accounts on this Mac:");
    for account in accounts::discover(&home_dir()) {
        let folder = if account.config_dir.is_empty() { "~/.claude".to_string() } else { short_path(Path::new(&account.config_dir)) };
        match accounts::logged_in(&defaults, &account) {
            Some(false) => println!("  {:<10} {:<22} not logged in, left out", account.name, folder),
            Some(true) => {
                println!("  {:<10} {:<22} logged in", account.name, folder);
                kept.push(account);
            }
            None => {
                println!("  {:<10} {:<22} could not be checked, kept", account.name, folder);
                kept.push(account);
            }
        }
    }
    write_private(&paths.config(), &Config::template(&kept, ""))?;
    let ctx = Ctx::load()?;
    ctx.tmux().ensure_conf()?;
    println!("\nwrote {}", paths.config().display());
    println!("next: `clb doctor`, then `clb new -a <account> -p <folder>` or just `clb`");
    Ok(0)
}

/// `clb accounts --all`: every Claude account on this Mac, as a table.
fn print_all_accounts(ctx: &Ctx) {
    let found = accounts::all(&ctx.cfg);
    let logins = accounts::logins(&ctx.cfg, &found);
    let running = registry::list(ctx, false);
    let rows: Vec<[String; 5]> = found
        .iter()
        .zip(&logins)
        .map(|(f, login)| {
            let n = running.iter().filter(|v| v.alive && f.in_config && v.meta.account == f.name).count();
            let mut login = login.line();
            if f.provider == crate::config::Provider::Codex { login.insert_str(0, "Codex · "); }
            if !f.exists {
                login = "no folder yet: never used".to_string();
            }
            if n > 0 {
                login.push_str(&format!(" · {n} running"));
            }
            [if f.shown() { "shown" } else { "hidden" }.to_string(), f.name.clone(), f.command.clone().unwrap_or_else(|| "-".to_string()), f.folder(), login]
        })
        .collect();
    let header = ["IN CLB", "NAME", "COMMAND", "FOLDER", "LOGIN"].map(str::to_string);
    let width = |i: usize| rows.iter().chain([&header]).map(|r| r[i].chars().count()).max().unwrap_or(0);
    let widths = [width(0), width(1), width(2), width(3)];
    for row in [&header].into_iter().chain(rows.iter()) {
        let mut line = String::new();
        for (i, cell) in row.iter().enumerate() {
            line.push_str(cell);
            if i < 4 {
                line.push_str(&" ".repeat(widths[i] - cell.chars().count() + 2));
            }
        }
        println!("{}", line.trim_end());
    }
    if found.is_empty() {
        println!("no Claude account was found on this Mac");
    }
    println!("\nshown = in clb's lists. `clb accounts show <name>` / `clb accounts hide <name>` change that;");
    println!("`clb accounts add` makes a new one.");
}

fn ws_command(ctx: &Ctx, action: WsCmd) -> Result<i32> {
    let home = &ctx.paths.home;
    let ids = |wanted: &[String]| wanted.iter().map(|w| registry::resolve(ctx, w)).collect::<Result<Vec<String>>>();
    match action {
        WsCmd::Group { group, sessions } => {
            let ids = ids(&sessions)?;
            let key = crate::layout::edit(home, |l| l.put(&group, &ids))?;
            let layout = crate::layout::load(home);
            let name = layout.find(&key).map_or(group.clone(), |g| g.name.clone());
            println!("{} in the group {name}", ids.join(", "));
        }
        WsCmd::Ungroup { sessions } => {
            let ids = ids(&sessions)?;
            match crate::layout::edit(home, |l| Ok(l.take_out(&ids)))? {
                0 => println!("none of them was in a group"),
                _ => println!("{} back in their folders' workspaces", ids.join(", ")),
            }
        }
        WsCmd::Rename { group, name } => {
            crate::layout::edit(home, |l| l.rename(&group, &name))?;
            println!("the group {group} is called {} now", name.split_whitespace().collect::<Vec<_>>().join(" "));
        }
        WsCmd::Drop { group } => {
            let dropped = crate::layout::edit(home, |l| l.drop_group(&group))?;
            match dropped.sessions.len() {
                0 => println!("removed the group {}", dropped.name),
                n => println!("removed the group {}; its {n} session{} are in their folders' workspaces again", dropped.name, if n == 1 { "" } else { "s" }),
            }
        }
    }
    Ok(0)
}

fn accounts_command(ctx: &Ctx, action: AccountCmd) -> Result<i32> {
    match action {
        AccountCmd::Add { name, dir, no_command, provider } => {
            let made = accounts::create(ctx, name.as_deref(), dir.as_deref(), !no_command, provider)?;
            let a = &made.account;
            let folder = short_path(Path::new(&a.config_dir));
            println!("added {}: its own config folder {folder}{}", a.name, if made.folder_existed { " (it was there already)" } else { "" });
            match &made.command {
                Some((command, Some(rc))) => {
                    println!("the command `{command}` is in {} now (open a new terminal to use it)", short_path(rc));
                    let backup = ctx.paths.home.join(format!("{}.before-clb", rc.file_name().and_then(|n| n.to_str()).unwrap_or("rc").trim_start_matches('.')));
                    if backup.exists() {
                        println!("the file as it was: {}", short_path(&backup));
                    }
                }
                Some((command, None)) => println!("the command `{command}` runs it already"),
                None => println!("no shell command was written"),
            }
            if let Some(note) = made.feed.note(&a.name) {
                println!("{note}");
            }
            println!("\nnext: log in with `clb accounts login {}`{}", a.name, made.command.as_ref().map(|(c, _)| format!(" (or run `{c}` in a new terminal)")).unwrap_or_default());
            Ok(0)
        }
        AccountCmd::Login { name } => {
            let found = accounts::find(&ctx.cfg, &name)?;
            println!("logging in to {} ({}) with the CLI's own login; your browser opens…\n", found.name, found.folder());
            let code = accounts::login_here(&ctx.cfg, &found)?;
            let login = accounts::login_of(&ctx.cfg, &found);
            println!("\n{}: {}", found.name, login.line());
            if login.logged_in == Some(true) && !found.shown() {
                println!("it is not shown in clb yet: `clb accounts show {}`", found.name);
            }
            Ok(if login.logged_in == Some(true) { 0 } else { code.max(1) })
        }
        AccountCmd::Show { name } => {
            let shown = accounts::set_shown(ctx, &name, true)?;
            println!("{} is shown in clb", shown.name);
            if let Some(note) = shown.feed.note(&shown.name) {
                println!("{note}");
            }
            Ok(if matches!(shown.feed, crate::feed::Wired::Failed(_)) { 1 } else { 0 })
        }
        AccountCmd::AutoApprove { name, state } => {
            let account = ctx.account(&name)?;
            if account.provider != crate::config::Provider::Codex { bail!("auto-approve is only available for Codex accounts"); }
            let on = state.as_deref().map_or(account.auto_approve, |s| s == "on");
            if state.is_some() {
                crate::config::Config::set_auto_approve(&ctx.paths, account, on)?;
            }
            println!("{} auto-approve is {} for new CLB sessions, including browser and Telegram launches", account.name, if on { "on" } else { "off" });
            Ok(0)
        }
        AccountCmd::Headless { name, state } => {
            let account = ctx.account(&name)?.clone();
            let wanted = match state.as_deref().map(str::to_ascii_lowercase).as_deref() {
                None => {
                    println!("{} starts its sessions {}", account.name, if account.headless { "headless (claude -p)" } else { "as interactive windows" });
                    return Ok(0);
                }
                Some("on" | "yes" | "true") => true,
                Some("off" | "no" | "false") => false,
                Some(other) => bail!("{other:?}: say on or off"),
            };
            if wanted && account.provider == crate::config::Provider::Codex { bail!("Codex sessions are interactive only"); }
            crate::config::Config::set_headless(&ctx.paths, &account.name, wanted)?;
            if wanted {
                println!("{} starts every new session headless (claude -p) now, also from the page and the bot", account.name);
            } else {
                println!("{} starts its sessions as interactive windows again", account.name);
            }
            println!("(sessions that run already stay as they are)");
            Ok(0)
        }
        AccountCmd::Credit { name, amount } => {
            let account = ctx.account(&name)?.clone();
            if let Some(amount) = amount {
                let usd = crate::credit::parse_amount(&amount)?;
                crate::credit::set_credit(ctx, &account.name, usd)?;
                match usd {
                    Some(usd) => println!("{} has ${usd:.2} left as of now; clb counts down from it", account.name),
                    None => println!("clb no longer counts down a credit for {}", account.name),
                }
            }
            let spent = crate::credit::spent(ctx, &account.name);
            println!("{}: {}", account.name, spent.line());
            if spent.credit.is_none() {
                println!("(say what the Console shows left: clb accounts credit {} <dollars>)", account.name);
            }
            Ok(0)
        }
        AccountCmd::Hide { name } => {
            let found = accounts::find(&ctx.cfg, &name)?;
            if !found.in_config {
                println!("{} is not in clb (it is not shown)", found.name);
                return Ok(0);
            }
            accounts::set_shown(ctx, &found.name, false)?;
            let running = registry::list(ctx, false).iter().filter(|v| v.alive && v.meta.account == found.name).count();
            print!("{} is hidden in clb: no card, and it is not offered for new sessions", found.name);
            match running {
                0 => println!(),
                1 => println!("; its running session goes on"),
                n => println!("; its {n} running sessions go on"),
            }
            println!("`clb accounts show {}` shows it again", found.name);
            Ok(0)
        }
    }
}

/// The age of a session's last sign of life, for lists.
pub fn age(view: &SessionView) -> String {
    let last = (view.last_ts / 1000).max(view.meta.created_at);
    fmt_dur(now_secs().saturating_sub(last))
}

fn print_sessions(views: &[SessionView]) {
    if views.is_empty() {
        println!("no sessions (start one with `clb new -a <account> -p <folder>`)");
        return;
    }
    println!("{:<5} {:<10} {:<30} {:<6} {:<26} {:<28} {}", "ID", "ACCOUNT", "STATE", "AGE", "NAME", "FOLDER", "LAST RESULT");
    for v in views {
        let result = v.last_result.as_deref().map(|r| one_line(r, 60)).unwrap_or_default();
        println!(
            "{:<5} {:<10} {:<30} {:<6} {:<26} {:<28} {}",
            v.meta.id,
            v.meta.account,
            one_line(&v.status.label(), 30),
            age(v),
            one_line(&v.name, 26),
            one_line(&short_path(Path::new(&v.meta.cwd)), 28),
            result
        );
    }
}

/// Open a session in the current terminal. Returns when the user detaches or the session ends.
pub fn attach_session(ctx: &Ctx, id: &str) -> Result<i32> {
    let view = registry::get(ctx, id)?;
    let tmux = ctx.tmux();
    let name = view.meta.tmux_name();
    if !tmux.has_session(&name) {
        bail!("session {id} has ended");
    }
    // While a terminal is attached the screen follows that terminal's size.
    let _ = tmux.run(&["set-option", "-w", "-t", &crate::tmux::Tmux::target(&name), "window-size", "latest"]);
    let mut argv = tmux.attach_argv(&name);
    let in_apple_terminal = std::env::var("TERM_PROGRAM").map_or(false, |t| t == "Apple_Terminal");
    if !ctx.cfg.attach_wrapper.is_empty() && in_apple_terminal {
        argv.insert(0, ctx.cfg.attach_wrapper.clone());
    }
    let status = Command::new(&argv[0])
        .args(&argv[1..])
        .env_remove("TMUX")
        .status()
        .with_context(|| format!("cannot run {}", argv[0]))?;
    // Back to the size the phone reads well, unless another terminal is still attached.
    if let Some(pane) = tmux.panes().get(&name) {
        if !pane.attached {
            let _ = tmux.resize(&name, ctx.cfg.cols, ctx.cfg.rows);
        }
    }
    Ok(status.code().unwrap_or(0))
}

/// The names of the commands a person can type (`clb <name>`).
pub fn command_names() -> Vec<String> {
    use clap::CommandFactory;
    Cli::command().get_subcommands().filter(|c| !c.is_hide_set()).map(|c| c.get_name().to_string()).collect()
}

/// Open a session's real screen in a new Terminal window (what `clb attach` does, started from
/// the page). A small `.command` file is written and opened; the Mac runs such a file in Terminal.
pub fn open_in_terminal(ctx: &Ctx, id: &str) -> Result<PathBuf> {
    let view = registry::get(ctx, id)?;
    if !ctx.tmux().has_session(&view.meta.tmux_name()) {
        bail!("session {id} has ended");
    }
    let file = in_terminal(ctx, "attach", id, &format!("Opens the clb session {id} in this window."), &format!("exec {} attach {id}", own_command(ctx)?))?;
    if !crate::util::open_with_system(&file.display().to_string()) {
        bail!("the Terminal window could not be opened; run `clb attach {id}` in a terminal instead");
    }
    Ok(file)
}

/// `clb accounts login <name>` in a new Terminal window (from the page or the bot): Claude's login
/// opens the browser on this Mac and waits there.
pub fn open_login_in_terminal(ctx: &Ctx, name: &str) -> Result<PathBuf> {
    if !accounts::valid_name(name) && name != "claude" {
        bail!("{name:?} is not an account's name");
    }
    let body = format!(
        "{} accounts login {name}\necho\necho 'You can close this window.'",
        own_command(ctx)?
    );
    let file = in_terminal(ctx, "login", name, &format!("Logs in to the Claude account {name} in this window."), &body)?;
    if !crate::util::open_with_system(&file.display().to_string()) {
        bail!("the Terminal window could not be opened; run `clb accounts login {name}` in a terminal instead");
    }
    Ok(file)
}

/// clb itself, with its home, as a shell command.
fn own_command(ctx: &Ctx) -> Result<String> {
    let exe = crate::util::own_path()?;
    Ok(format!(
        "/usr/bin/env CLB_HOME={} {}",
        crate::util::shell_quote(&ctx.paths.home.display().to_string()),
        crate::util::shell_quote(&exe.display().to_string()),
    ))
}

/// Write `<kind>-<name>.command` in clb's run folder (removing earlier ones of that kind).
fn in_terminal(ctx: &Ctx, kind: &str, name: &str, about: &str, body: &str) -> Result<PathBuf> {
    let run = ctx.paths.run_dir();
    // Files from earlier openings are not needed again.
    if let Ok(entries) = std::fs::read_dir(&run) {
        for entry in entries.flatten() {
            let file = entry.file_name().to_string_lossy().to_string();
            if file.starts_with(&format!("{kind}-")) && file.ends_with(".command") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    let script = format!("#!/bin/sh\n# {about} Written by clb; it can be deleted.\n{body}\n");
    let file = run.join(format!("{kind}-{name}.command"));
    std::fs::write(&file, script)?;
    std::fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn the_command_line_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn every_command_and_every_argument_is_explained() {
        let mut top = Cli::command();
        let help = top.render_help().to_string();
        assert!(help.contains("Examples:") && help.contains("clb <command> --help"));
        for sub in Cli::command().get_subcommands() {
            if sub.is_hide_set() {
                continue;
            }
            let name = sub.get_name();
            assert!(sub.get_about().is_some(), "`clb {name}` has no description");
            assert!(help.contains(&format!("  {name} ")), "`clb {name}` is missing from `clb --help`");
            for arg in sub.get_arguments() {
                assert!(arg.get_help().is_some(), "`clb {name}`: the argument `{}` has no description", arg.get_id());
            }
            for inner in sub.get_subcommands() {
                assert!(inner.get_about().is_some(), "`clb {name} {}` has no description", inner.get_name());
                for arg in inner.get_arguments() {
                    assert!(arg.get_help().is_some(), "`clb {name} {}`: the argument `{}` has no description", inner.get_name(), arg.get_id());
                }
            }
        }
    }

    #[test]
    fn examples_in_the_help_are_real_commands() {
        // Every example line that starts with `clb <word>` must name a command that exists.
        let names: Vec<String> = Cli::command().get_subcommands().map(|s| s.get_name().to_string()).collect();
        let texts = [TOP_HELP, NEW_HELP, ACCOUNTS_HELP, FOLDER_HELP, ANSWER_HELP, HINTS_HELP, CHOOSE_HELP, RM_HELP, MODE_HELP, MODEL_HELP, RENAME_HELP, RESUME_HELP, LS_HELP, ATTACH_HELP, SEND_HELP, KEY_HELP, SCREEN_HELP, CLOSE_HELP, GUI_HELP, SERVE_HELP, WS_HELP];
        let mut seen = 0;
        for text in texts {
            for line in text.lines() {
                // `  clb <word> …`; a bare `clb` followed by its explanation is not one of these.
                let Some(rest) = line.strip_prefix("  clb ").filter(|rest| !rest.starts_with(' ')) else { continue };
                let word = rest.split_whitespace().next().unwrap_or("");
                assert!(names.iter().any(|n| n == word), "the help shows `clb {word}`, which is not a command: {line}");
                seen += 1;
            }
        }
        assert!(seen > 20);
    }
}
