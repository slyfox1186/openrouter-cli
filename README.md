<div align="center">

# openrouter-cli

**Ask any AI model on [OpenRouter](https://openrouter.ai) to check your plan or your code, right from your terminal.**

[![Version 0.1.31](https://img.shields.io/badge/version-0.1.31-1f6feb?style=flat-square)](#update-or-uninstall) [![License MIT](https://img.shields.io/badge/license-MIT-1a7f37?style=flat-square)](LICENSE) [![Rust](https://img.shields.io/badge/Rust-2024%20edition-9a6700?style=flat-square)](#reference) [![Linux x86-64](https://img.shields.io/badge/platform-Linux%20x86--64-57606a?style=flat-square)](#before-you-start)

[What it does](#what-it-does) · [Install](#install) · [Sign in](#sign-in) · [First question](#ask-your-first-question) · [Costs](#what-costs-money) · [Privacy](#privacy-and-safety) · [AI assistants](#using-it-with-claude-code-or-codex) · [Problems](#when-something-goes-wrong) · [Reference](#reference)

</div>

## What it does

[OpenRouter](https://openrouter.ai) is a service that gives you **one account for hundreds of AI models** from many different companies. `openrouter-cli` is a small program that sends your question, along with any files you choose, to one of those models. The answer appears in your terminal as the model writes it.

Out of the box, your question is sent exactly as you wrote it. Add `--role review` and the model plays the part of a **careful reviewer** instead: it reads your plan or code and replies with a verdict, then a list of problems ordered from most to least serious. Each problem says *where* it is, *why* it matters and *how* to fix it.

It was made for people who work with AI coding assistants such as Claude Code and Codex, so the assistant can ask a *different* model to double-check its work. It is just as handy when you type the commands yourself.

```mermaid
flowchart LR
    A["You, or your AI assistant"] -->|"question and files"| B["openrouter-cli"]
    B -->|"HTTPS"| C["OpenRouter"]
    C --> D["The model you picked"]
    D -->|"answer"| B
    B --> E["Your terminal, plus a saved copy"]
```

Here is what you can expect from it:

- You pick a model by its exact ID, by a few words of its name, or by a short nickname you save.
- You can see a model's prices **before you spend a cent**. Searching for models and checking prices is ![Free](https://img.shields.io/badge/Free-1a7f37?style=flat-square).
- A saved OpenRouter key is always ***encrypted***. The program has no way to save it as plain text. You can also supply a key through `OPENROUTER_API_KEY` without saving it.
- Every answer is saved to a file on your computer, and every charge goes into a local cost log.
- Follow-up questions can continue the same conversation.
- Private routing is on by default. How long a request may be kept depends on your OpenRouter privacy settings and the provider's policy ([details](#privacy-and-safety)).

## Before you start

You will need:

- [ ] A **Linux** computer with a 64-bit Intel or AMD processor (*x86-64*) and the standard GNU C library (*glibc*). Ubuntu, Debian, Fedora and Arch all use glibc.
- [ ] **systemd 256 or newer** to save your key encrypted. Type `systemctl --version` to see yours. On an older system, such as Debian 12 or Ubuntu 24.04, set `OPENROUTER_API_KEY` instead ([how](#sign-in)). Debian 12 can also save keys with a [small helper](#save-a-key-on-debian-12).
- [ ] An **OpenRouter account** from [openrouter.ai](https://openrouter.ai). Paid questions need credits on that account.
- [ ] These build tools: **git**, **Rust 1.99 or newer** with Cargo, a **C compiler** (GCC or Clang, for the cryptography library) and **binutils**.
- [ ] An internet connection the first time you build. Cargo downloads the libraries from crates.io, pinned to exact versions and checked against the fingerprints (SHA-256) in `Cargo.lock`.

On **Ubuntu 26.04**, this command installs every build tool except Rust:

```bash
sudo apt install git gcc binutils
```

Ubuntu 26.04's own `cargo` package is Rust 1.93, which is too old, so install Rust from [rustup.rs](https://rustup.rs). On other distributions, install the matching packages with your package manager, and use rustup when the packaged Rust is older than 1.99. Cargo checks the version before it compiles anything and names the version it needs when yours is too old.

## Install

Copy and paste these three lines into a terminal:

```bash
git clone https://github.com/slyfox1186/openrouter-cli.git
cd openrouter-cli
./build.sh
```

The build script does all of this for you:

1. Downloads the pinned libraries, the first time only.
2. Builds the program and checks how it is linked.
3. After the checks pass, creates `~/.local/bin/` if needed and installs the program as `~/.local/bin/openrouter-cli`.

To run the self-tests before installing, use `./build.sh --test`. They run *offline* against a pretend server, so they never use a real key and **never cost money**. Some tests wait for timeouts on purpose, so give them a few minutes.

Now check that it worked:

```bash
openrouter-cli --version
```

You should see `openrouter-cli 0.1.31`.

<details>
<summary><b>It says "command not found"</b></summary>

<br>

Your shell does not look in `~/.local/bin` yet. Add it to your search path, then open a new terminal:

```bash
echo 'PATH="$HOME/.local/bin:$PATH"' >> ~/.bashrc
echo 'export PATH' >> ~/.bashrc
```

Using Zsh? Put the same two lines in `~/.zshrc` instead. Using Fish? Run `fish_add_path ~/.local/bin` once.

</details>

## Sign in

Run this once:

```bash
openrouter-cli login
```

The program walks you through four steps:

1. It prints a link. Open it in a web browser. *Using SSH?* The browser can be on any computer.
2. Sign in to OpenRouter and approve access.
3. Copy the code that the browser shows you.
4. Paste the code back into the terminal and press <kbd>Enter</kbd>.

That's it. OpenRouter creates a new key for this computer, and `openrouter-cli` stores it encrypted. To confirm you are signed in:

```bash
openrouter-cli status
```

**Already have an OpenRouter key?** Run `openrouter-cli auth set` and paste it when asked. Nothing you type is shown on screen.

### Use an environment variable instead

When no key is saved, the program uses the `OPENROUTER_API_KEY` environment variable. This works without systemd, so use it on Debian 12, Ubuntu 24.04, or anywhere `login` cannot save a key. Create a key on OpenRouter's [API keys](https://openrouter.ai/settings/keys) page, then enter it at a hidden prompt (Bash):

```bash
read -rs OPENROUTER_API_KEY
export OPENROUTER_API_KEY
openrouter-cli status
```

After the first line, paste the key and press <kbd>Enter</kbd>. It lasts until you close that terminal. `status` shows `API key: from OPENROUTER_API_KEY`.

A saved key is used first, so run `openrouter-cli logout` if you want the variable to take over. Questions, explicit health probes, `status`, `account balance` and `spend --resolve` use it; the Management key commands still need a saved Management key.

**An environment variable is not encrypted.** Other programs you run can read it, so use `login` where it works. Never put a key on a command line or in the settings file; the program refuses a key it finds there.

## Ask your first question

**Step 1.** Search for a model. This is ![Free](https://img.shields.io/badge/Free-1a7f37?style=flat-square) and needs no key.

```bash
openrouter-cli find "gemini"
```

**Step 2.** Look at its prices and limits. Also ![Free](https://img.shields.io/badge/Free-1a7f37?style=flat-square). Replace `AUTHOR/MODEL` with an exact ID from the search results. An ID is the model's name at OpenRouter: who makes it, a slash, then the model, as in `google/gemini-4-argon`. It is not a folder on your computer.

```bash
openrouter-cli show AUTHOR/MODEL
```

**Step 3.** Give it a short nickname so you never have to type the full ID again. The examples on this page use the nickname `reviewer`, which only works after this step.

```bash
openrouter-cli save reviewer AUTHOR/MODEL
```

**Step 4.** Ask your question. This one is ![Usually paid](https://img.shields.io/badge/Usually%20paid-cf222e?style=flat-square) unless the price from step 2 was zero.

```bash
openrouter-cli -m reviewer "Explain what a race condition is in three sentences."
```

Here `-m` picks the model, and the question goes out as written. Add `--role review` to have the model review whatever you send it, which is what the review recipes below do with your own files.

### What you will see

The CLI streams reasoning text or summaries to stderr by default when the provider returns them. The answer appears on stdout as the model writes it. Some models take **several minutes** to start the answer.

```text
openrouter-cli: asking AUTHOR/MODEL (role plain, effort high, up to 64000 output tokens, zdr, requested providers TAG (from -p))
openrouter-cli: HTTP 200, event stream opened
openrouter-cli: 10s, no answer text yet | 250 bytes | 10 comments | 0 data events | last activity 1s ago
openrouter-cli: reasoning:
I'll check which process holds the lock.
openrouter-cli: answer started after 41s
```

Progress goes to stderr every 10 seconds for the first minute and every 30 seconds after that. The CLI skips a heartbeat if answer text arrived during that interval. If the answer pauses, it shows how long ago the last text arrived.

- `waiting for response headers` means the CLI has no HTTP status yet. `event stream opened` means OpenRouter started a streaming response. It can still return an error.
- The requested providers restrict routing. The CLI prints `provider reported` only if OpenRouter identifies a selected provider before the first text is printed. Often that information arrives with the final usage figures.
- Comments keep the connection alive. Each data event is a complete JSON object and may contain only metadata. An incomplete SSE frame means the parser is waiting for more input.
- Last activity includes upload progress, response headers and any body bytes. Comments reset the idle timeout. They leave the last event and answer times unchanged. The total timeout runs throughout the call.

If only comments arrive, model progress is unknown. The CLI cannot tell whether the model is reasoning or predict when the answer will arrive. A repeated question can incur another charge.

Use `--hide-reasoning` to suppress reasoning for one question, including every member of a group. The option leaves reasoning effort and progress messages unchanged. On the next session turn, reasoning is visible again unless you repeat the option.

Reasoning can contain details from your question or files. If you capture stderr or combine it with stdout, those details can end up in your log. The CLI keeps reasoning out of stdout, saved answers and session history. Group output labels each reasoning line with the member's name.

When the answer is finished, two lines show where the answer was saved, then the price, which model and provider answered and how many tokens were used. If OpenRouter reports the served tier, it appears after the provider name, for example `via DeepInfra (flex)`.

```text
openrouter-cli: answer file: /path/to/answer.md
openrouter-cli: cost ... | MODEL via PROVIDER | in ... (cached ...) | out ... (reasoning ...)
```

The `cached` and `reasoning` counts appear only when they are above zero. The cost log keeps every count, zero or not reported included.

In a terminal a blank line sits above and below the answer, and the progress lines are dimmed, so the answer is easy to pick out:

```text
openrouter-cli: answer started after 41s

A race condition happens when two parts of a program ...

openrouter-cli: answer file: /path/to/answer.md
openrouter-cli: cost ... | MODEL via PROVIDER | ...
```

Those blank lines are only for reading. The answer and the `openrouter-cli:` lines travel on separate channels (stdout and stderr), so `> answer.md` and pipes receive the answer alone, and the saved answer file never contains them.

## Everyday recipes

**Put the question anywhere among the options** with `-q "text"`, `--query "text"` or `--query="text"`. You can still give the question without a flag. Supply it only once. Use `-q -` to read from standard input.

For options that take a value, use `--model NAME`, `--model=NAME` or `-m NAME`. From 0.1.28, `-m=NAME` and assignments to flags such as `--refresh=false` are errors. Omit a flag to leave it off. Everything after a standalone `--` is literal, even after a subcommand.

```bash
openrouter-cli -q "What is fp8?" -m reviewer
openrouter-cli -m reviewer --query="Review this file." -f plan.md
```

**Upgrading to 0.1.26?** Change `-q fp8` to `-Q fp8` or `--quant fp8` in questions and `show` commands. Lowercase `-q fp8` now asks the model the literal question `fp8`.

**Review several files at once.** `--role review` turns on the reviewer. Give `-f` a filename or a quoted pattern. Lines are numbered, so the reviewer can point at exact lines.

```bash
openrouter-cli -m reviewer --role review -f 'src/*.rs' -f 'tests/cli/*.rs' "Review the code and tests."
```

Quote patterns so the CLI receives each one as a single argument. `*`, `?` and bracket expressions match within one directory level. A leading dot must appear explicitly in the pattern to match hidden names. An existing literal path takes precedence, including names such as `report[1].txt`. Each pattern attaches its matching files in sorted order and skips directories. Repeating `-f` preserves the order you give and includes overlapping files each time. A pattern that selects no files stops the request before sending.

**Review your latest code changes.** A `-` in place of the question reads it from the pipe.

```bash
git diff | openrouter-cli -m reviewer --role review -
```

`git diff` only shows unstaged changes to files git already tracks, so it can print nothing, and an empty question is refused. To send the changes from your last commit instead (the repository needs at least two commits):

```bash
git diff HEAD~1 HEAD | openrouter-cli -m reviewer --role review -
```

**Send a long question.** Type it between the two `EOF` lines.

```bash
openrouter-cli -m reviewer --role review -f plan.md - <<'EOF'
What I am trying to do, what I changed,
and what I want you to check...
EOF
```

**Ask an ordinary question.** Leave `--role` out and the model answers in its own words, with no review format:

```bash
openrouter-cli -m reviewer "Explain this design."
```

**Have a back-and-forth conversation.** Give it a name with `--session`. Later rounds use the same model automatically, so leave out `-m`.

```bash
openrouter-cli -m reviewer --role review --session review -f plan.md "Review this plan."
openrouter-cli --session review -f plan.md "I fixed the second problem. Review the updated plan."
```

The session remembers the conversation and the role it started with, but **it does not reread your files**. Attach a changed file again with `-f`. *Each round resends the whole conversation*, so later rounds can cost more than earlier ones.

To list only zero data retention (ZDR) compatible endpoints, run `openrouter-cli show MODEL --zdr on`. Use `--zdr off` for endpoints outside OpenRouter's ZDR list. Rows marked `Safety Retention` require the corresponding OpenRouter account setting to be eligible under ZDR. A question accepts the same `--zdr on|off` and `-Q FORMAT`, and OpenRouter enforces them on the request: `openrouter-cli -m MODEL -Q fp8 --zdr on "Q"` uses only ZDR endpoints serving fp8.

To filter by precision, use `openrouter-cli show deepseek/deepseek-v4.1-flash-1214 -Q fp8`. `--quant` and `--quantization` also work. Add `--zdr on` to require both filters. Each row shows its reported `QUANTIZATION`. Precision names are case-insensitive. For example, `fp4` and `mxfp4` select different rows, and `unknown` selects endpoints without a reported precision.

**Choose a specific provider.** Copy a tag from the `TAG` column of `show MODEL` and put it after the model with a colon:

```bash
openrouter-cli -m AUTHOR/MODEL:TAG "Review this plan."
```

The tag is everything after the **last** colon, so a nickname works too (`-m reviewer:TAG`). `-p TAG` does the same and can be repeated to allow several providers, but `:TAG` and `-p` cannot be used together. A model whose exact ID already has a colon, such as `AUTHOR/MODEL:free`, is used whole, and `AUTHOR/MODEL:free:TAG` adds a tag to it. OpenRouter's variant words (`:nitro`, `:floor`, `:exacto`, `:online`, `:thinking`, `:extended`, `:batch`) are refused rather than treated as tags; any other word after the last colon is read as a tag, and the progress line shows it before the answer starts.

**Save a provider for a model.** `pin` remembers the provider, so every later question to that model uses it, whether you name the model by ID, nickname or plain words, and in every round of a `--session`:

```bash
openrouter-cli pin AUTHOR/MODEL TAG          # one or more tags; replaces any saved before
openrouter-cli list                          # nicknames, then every saved provider
openrouter-cli -m AUTHOR/MODEL --any-provider "Q"   # ignore it for one question
openrouter-cli unpin AUTHOR/MODEL            # forget it
```

A `:TAG` or `-p` on one question replaces the saved provider for that question only. `--any-provider` sends no provider list at all, so OpenRouter chooses; your privacy setting still applies. A saved provider belongs to the exact model ID it was saved for: it stays when you remove that model's nickname, and it does not move when a nickname or an `~author/family-latest` ID later points somewhere else. `show MODEL` shows the saved provider, if any. `unpin` also accepts the exact ID that `list` prints, which clears a provider saved for a model that has since left OpenRouter's list.

Use `--service-tier flex` to try discounted Flex endpoints first, subject to your provider and privacy filters.

```sh
openrouter-cli -m AUTHOR/MODEL --any-provider --service-tier flex "Your question"
```

OpenRouter limits fallback to endpoints with input and output prices at or below the Flex rates. If the eligible pool contains no Flex endpoint, OpenRouter can charge standard rates. To require a specific Flex route, select its full tag with `-p`. Group questions pass the requested tier to each member. `--service-tier` and `--preflight` are mutually exclusive because preflight filters the standard routing pool. Omitting the flag leaves tier selection to OpenRouter and the workspace default. [OpenRouter routing rules](https://openrouter.ai/docs/guides/features/service-tiers#how-routing-works)

**Ask a group of models at once.** Save a group once, with the models separated by commas, then ask every member with `-g`:

```bash
openrouter-cli group add coding "google/gemini-4-carbon,deepseek/deepseek-v4.1-flash-1214"
openrouter-cli -g coding -e high --max-output-tokens 250000 --role review -f plan.md "Review this plan."
```

Every member is asked at the same time, and **each one is a separate paid question**. Before anything is sent, every member is checked (its model, its provider, your options and any session), so a mistake stops the whole group for free. Each answer is printed under a `===== MEMBER (MODEL) =====` line as it finishes (just `===== MODEL =====` when the member is written as that exact id), the progress lines of each member start with `[MEMBER]`, and a summary at the end says which members completed. A member can carry its own provider (`AUTHOR/MODEL:TAG`), and a provider saved with `pin` applies to its model as usual. `-g` cannot be combined with `-m` or `-p`.

```bash
openrouter-cli group list                              # every group and its members
openrouter-cli group add coding "qwen/qwen3-coder-next"              # add a member
openrouter-cli group remove coding "google/gemini-4-carbon"           # remove a member
openrouter-cli group remove coding                     # remove the whole group
```

A group has at most 8 members and asks each model once. Quote the list when it contains spaces. `group remove` matches members exactly as `group list` prints them.

With `--session NAME`, each member keeps its own conversation. For the next round, repeat `-g` and `--session` and leave out `--role` and `-s`, just like a one-model session. A group conversation belongs to the group that started it, so another group cannot reuse its session name. Later rounds may ask only members from the first round, each of which must already have history (asking some of them works). After adding a member, start a new session name.

If some members fail, the others' answers are still shown. **Never run the whole group again just because one member failed**: ask only that member again with `-m`, after checking `openrouter-cli spend`.

**Ask a question that starts with a dash** or matches a command name. Use `-q` anywhere among the options or put `--` before a final positional question.

```bash
openrouter-cli -m reviewer -- "--force: is this flag safe?"
```

## Check provider health

```bash
openrouter-cli health MODEL --json
openrouter-cli models health MODEL -p TAG
openrouter-cli health MODEL -p TAG --probe --timeout 15
openrouter-cli -m MODEL:TAG --preflight "Your question"
openrouter-cli -m MODEL --preflight --preflight-strict "Your question"
```

`health MODEL` reads fresh public metadata without sending inference or requiring a key. Copy a route tag from the listing. The retrieval time tells you when the CLI fetched the report. OpenRouter's uptime, latency (seconds to first token), and throughput (tokens per second) describe recent traffic. Public ZDR membership and these measurements cannot establish eligibility under your account settings.

Five-minute uptime below 80% is unhealthy. From 80% to below 98% it is degraded. A nonzero status also counts as degraded unless uptime already shows unhealthy. Healthy requires at least 98% and status zero. Insufficient evidence is unknown. A passive listing can therefore exit successfully even when every route is unhealthy.

`--preflight` checks the routes eligible under your single question's privacy and provider settings before sending it. It skips known unhealthy routes when the restriction can be expressed precisely and stops if all eligible routes are unhealthy. Metadata lookups share a five-second deadline. If the lookup fails, ordinary preflight warns and proceeds with your original routing. Adding `--preflight-strict` requires a successful lookup and a route with healthy evidence. For a regional or service-tier route, name its full tag explicitly when strict filtering would otherwise opt into that route. Groups do not support preflight. Neither mode runs a probe.

`--probe` sends a potentially **paid** nonstreaming completion using a fixed test message and up to 64 output tokens. It requires one explicit, unambiguous endpoint tag. Use `--privacy zdr|no-training` to override the configured policy. The probe deadline is 15 seconds by default and accepts 1 to 120 seconds, subject to shorter configured timeouts. A timeout can still incur a charge. `spend` includes probes, and `spend --resolve` can look up an unknown charge when a generation ID is available. A probe saves no answer or session. A responsive result applies to the tested routing scope and small request. It cannot predict how a large or streaming question will perform.

Health uses exit 2 for usage, 4 for model resolution, 5 for unavailable metadata, blocked routing or failed checks, 7 for configuration and 8 for interruption. A truncated response can exit 6. Exit 9 means probe accounting could not be saved after a potentially paid call. Do not automatically retry.

## What costs money?

| What you run | Cost |
| --- | --- |
| A question: `openrouter-cli -m MODEL "..."` | ![Usually paid](https://img.shields.io/badge/Usually%20paid-cf222e?style=flat-square) |
| `health MODEL` and the metadata step of `--preflight` | Free |
| `health MODEL -p TAG --probe` | One potentially billed completion |
| Each follow-up round in a `--session` | ![Usually paid](https://img.shields.io/badge/Usually%20paid-cf222e?style=flat-square) |
| A group question: `openrouter-cli -g NAME "..."` | ![Usually paid](https://img.shields.io/badge/Usually%20paid-cf222e?style=flat-square), once per member |
| `find`, `show`, `save`, `remove`, `list`, `pin`, `unpin`, `group add`, `group remove`, `group list` | ![Free](https://img.shields.io/badge/Free-1a7f37?style=flat-square) |
| `status`, `account balance`, `account keys`, `account credits`, `account activity` | ![Free](https://img.shields.io/badge/Free-1a7f37?style=flat-square) |
| `spend`, `spend --resolve` | ![Free](https://img.shields.io/badge/Free-1a7f37?style=flat-square) |
| `login`, `logout`, `auth set`, `--help`, `--version` | ![Free](https://img.shields.io/badge/Free-1a7f37?style=flat-square) |

A question costs whatever the model's published price says, so it is free only when `show` lists a price of zero.

**A paid question is never retried automatically**, because a retry could charge you twice. If a question fails, the program tells you, and you decide whether to try again.

### Keep an eye on spending

```bash
openrouter-cli spend              # everything so far
openrouter-cli spend --since 7d   # the last 7 days (also: today, 30d, all)
openrouter-cli spend --resolve    # look up charges that were not known yet
openrouter-cli account balance    # usage and limit of your key
```

Sometimes OpenRouter reports a charge a little later. Until then the cost shows as *unknown*, which is different from zero. `spend --resolve` fetches it for free.

<details>
<summary><b>See your whole account (needs a Management key)</b></summary>

<br>

OpenRouter offers a separate *Management key* in its settings. With one, you can list every key on your account, see credits bought and used, and see usage by day, model and provider. The Management key is **only used for these account commands** and is never sent with a question.

```bash
openrouter-cli auth set --management
openrouter-cli account keys
openrouter-cli account credits
openrouter-cli account activity --days 7
```

`--days` accepts 1 to 30 completed UTC days (default 30), written in plain digits with no leading zero.

Create the key on OpenRouter's [Management keys](https://openrouter.ai/settings/management-keys) page. An ordinary API key does not work here, and `auth set --management` refuses one. When OpenRouter turns down an account request, the error shows the reason OpenRouter gave.

</details>

## Privacy and safety

**A saved key is encrypted.** It is stored with [systemd-creds](https://www.freedesktop.org/software/systemd/man/latest/systemd-creds.html), which locks it to *your user account on this computer*. A copy on another computer will not open, so sign in separately on each computer. If encryption is not available (some containers, for example), the program stops with an error rather than saving your key unprotected. A key in `OPENROUTER_API_KEY` is never saved, but the variable itself is not encrypted.

**It sends what you give it.** Your question, your extra instructions, the conversation history and every attached file go to OpenRouter exactly as they are. Nothing is scanned for passwords or keys, and files such as `.env` are attached like any other file, so *look at what you send*.

**Private routing is on by default.** The default setting, `--privacy zdr`, only uses providers that do not train on your data and are listed as *zero data retention* (ZDR). Your OpenRouter privacy settings may also allow *Safety Retention* providers, which may keep requests. What is kept in the end depends on those settings and on each provider's policy. Read [OpenRouter's privacy guide](https://openrouter.ai/docs/guides/features/zdr) before sending sensitive material. If a model has no zero-retention provider, `--privacy no-training` lets you use it, but that provider may keep your request.

**Your history stays on your computer** as plain text files. Key encryption does not cover your saved questions and answers.

**It never prints your key** or the text of your requests on its own. Error messages from OpenRouter are shown as OpenRouter sent them, shortened if very long and with terminal control codes made harmless, so they can repeat text you sent, including a key you pasted into a question. Model names and other details it shows also have hidden terminal control codes made harmless; the answer itself is shown unchanged.

## Using it with Claude Code or Codex

Two folders in this repository are for people who work with AI coding assistants. You do not need either one to use `openrouter-cli` yourself, and neither is installed unless you ask for it.

| Folder | What it is | Works with |
| --- | --- | --- |
| `skills/openrouter-cli/` | A *skill*: `SKILL.md`, the instructions your assistant reads when you ask it to consult another model, and `agents/openai.yaml`, its entry in the Codex skill menu. Codex loads it only when you type `$openrouter-cli`. It teaches the assistant the commands, has it check prices before a paid question, and tells it how to judge the answer. | Claude Code and Codex |
| `commands/` | `LLM_PLAN_SIGNOFF.md`, a Claude Code *slash command*. When you type `/LLM_PLAN_SIGNOFF`, Claude writes a plan and has two outside models (Codex, and DeepSeek through `openrouter-cli`) review it until both approve, and only then changes your files. | Claude Code only |

### Install the skill

Run this from the cloned folder:

```bash
./build.sh --with-skills
```

It builds and installs the program as usual, then creates two links:

- `~/.codex/skills/openrouter-cli` points to the `skills/openrouter-cli` folder in your clone. Codex looks for skills here.
- `~/.claude/skills/openrouter-cli` points to the link above. Claude Code looks for skills here.

Because they are links and not copies, `git pull` updates the skill as well. *Keep the cloned folder where it is*, because the links point into it. The script never replaces a real file or folder that already has one of those names; it stops and tells you instead.

To try it, start a new Claude Code session and say something like *"ask Gemini to review this plan"*, or load the skill yourself by typing `/openrouter-cli`. In Codex, name the skill in your request: *"$openrouter-cli ask Gemini to review this plan"*. The assistant should look up the model and show you its prices before it asks anything.

The skill tells the assistant to show you the model and its prices and to wait for your approval before a paid question, unless you have given it standing permission, for example in your `CLAUDE.md` or `AGENTS.md`. Any spending limits and funds checks you require still apply. It also tells the assistant never to touch your keys.

### Install the Claude Code command

The build script does not install this one. Run these two lines from the cloned folder:

```bash
mkdir -p ~/.claude/commands
ln -s "$PWD/commands/LLM_PLAN_SIGNOFF.md" ~/.claude/commands/LLM_PLAN_SIGNOFF.md
```

If `ln` says *File exists*, you already have a command with that name. Look at it and move it somewhere else first, then run the `ln` line again. Like the skill, the command is a link into your clone, so `git pull` keeps it current.

Start a new Claude Code session and type `/LLM_PLAN_SIGNOFF`, optionally followed by what to work on, for example `/LLM_PLAN_SIGNOFF fix the timeout in src/sse.rs`. Claude never starts it by itself.

Before you use it:

- It needs `codex` and `openrouter-cli` on your `PATH`, each already signed in.
- Each review round makes two paid calls, one per reviewer, and rounds continue until both approve the same plan.
- It asks you before switching any reviewer to a different model, and it never commits or pushes without your approval.
- It keeps its plans and review answers in `/tmp/PLAN_REVIEW/`.

### Remove them

`./build.sh --uninstall` removes the skill links together with the program; add `--no-skill` to keep the links. To remove the command, run `rm ~/.claude/commands/LLM_PLAN_SIGNOFF.md`. That deletes only the link, not the file in your clone.

## When something goes wrong

Every command explains itself with `-h` or `--help`, for example `openrouter-cli spend --help`.

When a command fails, it prints a short message and ends with an *exit code*. Your shell shows the code of the last command with `echo $?`.

| Code | What happened | What to do |
| :---: | --- | --- |
| **0** | It worked. | Nothing. |
| **1** | Something unexpected went wrong inside the program. | Read the message. Report it if it repeats. |
| **2** | The command was typed wrong. | Check `openrouter-cli --help`. Give the question once, with `-q` or as a positional argument. |
| **3** | Stopped before sending. The input was too big, the session was busy, or the cost log could not be written. For a single question: ![Nothing was sent or charged](https://img.shields.io/badge/Nothing%20was%20sent%20or%20charged-1a7f37?style=flat-square) | Send less, or wait for the other question in that session to finish. |
| **4** | The model name was not found or matched more than one model, the group or member was not found, or `unpin` found no saved provider. | Pick one of the printed choices, or use the exact ID. `list` and `group list` show what is saved. |
| **5** | OpenRouter or the network had a problem, the key was rejected, or no provider matched your model, provider and privacy choices. | Read the message. For "no provider", check the tags with `show`; a saved provider is cleared with `unpin` or skipped with `--any-provider`. Trying again is another paid question. |
| **6** | The answer was cut short, for example because it ran out of room. | Any partial answer is kept in the file named on the `answer file:` line, unless the message says saving failed. When it ran out of room, the message says how much went to thinking and to the answer when OpenRouter reports those counts, and whether a higher `--max-output-tokens` can help or only a lower `-e` or less input. Trying again is another paid question. |
| **7** | A setup problem, such as no key stored or set in `OPENROUTER_API_KEY`, a malformed `OPENROUTER_API_KEY`, a key that cannot be decrypted, a key found in the settings file, a bad setting, or a damaged `models.json`, `providers.json` or `groups.json`. | For a key problem, run `openrouter-cli status` and follow what it says. For a damaged file, the message names it: fix or remove that entry. While `providers.json` is damaged, `-p`, `:TAG` and `--any-provider` still work for one question. |
| **8** | You interrupted it (for example with <kbd>Ctrl</kbd>+<kbd>C</kbd>), while the answer was arriving or while the cost was being looked up. | Any partial answer is kept in the file named on the `answer file:` line, unless the message says saving failed. |
| **9** | The answer arrived, but saving the answer, cost or session failed. ![You may have been charged](https://img.shields.io/badge/You%20may%20have%20been%20charged-9a6700?style=flat-square) | Use the answer shown on screen. **Do not just run it again.** |

For a group question (`-g`), the code is 8 when it was interrupted, 1 when a member ended unexpectedly, 0 when every member completed, and otherwise the code of the first member that did not complete. The summary lines show what happened to each member, and each member's cost line shows what it charged.

After any failed paid question, look at the saved answer and at `openrouter-cli spend` *before* deciding to ask again. If an interruption, a network failure or a cut-short answer also had a saving problem, the program reports code 8, 5 or 6 rather than 9. If an interruption cuts short the final cost bookkeeping, the program waits at most two seconds for its log locks and tells you about any record it could not save.

## Update or uninstall

**To update**, get the latest code and build again:

```bash
git pull
./build.sh
```

The new version replaces the old one in a single step.

**To uninstall**, run this from the cloned folder:

```bash
./build.sh --uninstall
```

If you installed with `--bin-dir`, pass the same `--bin-dir` again. Uninstalling removes the program and the skill links. It leaves your keys, settings, history and cost log where they are.

To remove your stored keys as well, run `openrouter-cli logout` **before** uninstalling. Your key still works at OpenRouter until you delete it in your [OpenRouter key settings](https://openrouter.ai/settings/keys).

## Reference

Everything below is optional detail. Click a heading to open it.

<details>
<summary><b>All commands</b></summary>

<br>

| Command | What it does |
| --- | --- |
| `openrouter-cli [OPTIONS] [QUERY]` | Ask one question, either as `QUERY` or with `-q`. Use `-` to read from standard input. |
| `find [--refresh] WORDS` | List models matching the words. `--refresh` downloads a fresh model list first. |
| `health MODEL [-p TAG] [--privacy MODE] [--json] [--probe [--timeout N]]` | List recent public endpoint measurements. Add `--probe` with one full tag for a paid test. |
| `show MODEL [--zdr on\|off] [-Q FORMAT]` | Filter provider rows by ZDR compatibility, quantization, or both. Prices, context and output limits, the default output budget, reasoning efforts and provider tags. |
| `save ALIAS MODEL_ID` | Save a nickname for an exact model ID. A model has one nickname, so a new one replaces the old. |
| `remove ALIAS` | Delete a saved nickname. |
| `list` | List saved nicknames, then every saved provider. |
| `pin MODEL TAG...` | Save the providers every later question to that model uses. Replaces earlier tags. |
| `unpin MODEL` | Forget a model's saved provider. Accepts the exact ID `list` prints. |
| `group add NAME MODELS` | Create a group or add members. MODELS is one argument with commas, such as `"A/B,C/D:TAG"`. |
| `group remove NAME [MODELS]` | Remove the listed members, or the whole group when none are given. |
| `group list` | Every group and its members. |
| `spend [--since PERIOD] [--resolve]` | Totals from the cost log. PERIOD is `today`, `7d`, `30d` or `all`. With `--resolve`, only calls in that period are looked up. |
| `login [--replace]` | Sign in with your browser and store a new key. |
| `logout [--management]` | Delete stored keys from this computer. `--management` deletes only the Management key. |
| `auth set [--management] [--replace]` | Store an existing key, typed at a hidden prompt or piped in. |
| `status` | Who is signed in, plus key usage and limits. |
| `account balance` | Usage and limit of your key. |
| `account keys` | Every key on your account (Management key). |
| `account credits` | Credits bought and used (Management key). |
| `account activity [--days N]` | Usage per day, model and provider (Management key). |

`find`, `show`, `health`, `save`, `remove`, `list`, `pin` and `unpin` also work with `models` in front, for example `openrouter-cli models save ALIAS MODEL_ID`.

`login` and `auth set` never overwrite a stored key unless you add `--replace`. Keys are checked with OpenRouter before they are stored. Deleting a key from this computer does not delete it at OpenRouter.

**How model names are matched.** `-m` accepts an exact ID, a saved nickname, an `~author/family-latest` ID or plain words. An exact ID wins over a nickname, and a nickname wins over plain words. Plain words that match exactly one model are used without saving anything. Only `save` creates a nickname. The model list is cached; if an automatic refresh fails, the old list is used with a dated warning, but a failed `--refresh` is reported as an error.

</details>

<details>
<summary><b>All question options</b></summary>

<br>

| Option | What it does |
| --- | --- |
| `-q`, `--query TEXT` | Put the question anywhere among the options. `--query=TEXT` also works. Use `-q -` to read from standard input. |
| `-m`, `--model MODEL[:TAG]` | The model: nickname, exact ID, `~author/family-latest` or plain words. `:TAG` after it uses only that provider for this question. |
| `-g`, `--group NAME` | Ask every model in a saved group at once, one paid question per member. Not combined with `-m` or `-p`. |
| `-f`, `--file FILE` | Attach a filename or quoted pattern with line numbers. Repeat for additional selections. A name that is not valid UTF-8 text is refused, as is any other such argument. |
| `--role plain\|review` | `plain` (default) sends your question as written. `review` asks for a verdict and findings ordered by severity. |
| `-s`, `--system-prompt TEXT` | Extra instructions for the model, sent as its system prompt. `-s @FILE` reads them from a file. |
| `-e`, `--effort LEVEL` | How hard the model thinks: `max`, `xhigh`, `high`, `medium`, `low`, `minimal` or `none`. Models that cannot choose ignore it. |
| `--hide-reasoning` | Suppress reasoning text and summaries on stderr for this question or group. |
| `--max-output-tokens N` | Most tokens the model may write, thinking included, up to the model's own limit. Leave it out to use the default (`OPENROUTER_CLI_MAX_OUTPUT_TOKENS`); a smaller number can cut the answer off while its thinking is still billed. Write the number in plain digits; one with a leading zero, such as `010`, is refused. |
| `-p`, `--provider TAG` | Use only this provider for this question, replacing a saved one. Copy tags from `show`. Repeat for more. Not combined with `:TAG`. |
| `--preflight` | Inspect recent public health before sending a single question. |
| `--preflight-strict` | With `--preflight`, require a successful lookup and healthy evidence. |
| `--any-provider` | Ignore the saved provider for this question and let OpenRouter choose. Your privacy setting still applies. |
| `--service-tier TIER` | Request `default`, `flex`, `priority` (also `fast`), or `ultrafast`. |
| `--privacy MODE` | `zdr` (default) or `no-training`. See [Privacy and safety](#privacy-and-safety). |
| `--zdr on\|off` | `on` selects `--privacy zdr`. `off` selects `--privacy no-training` and still allows ZDR endpoints. Conflicting `--privacy` values are refused. In a `show` listing, `off` displays only endpoints outside the ZDR list. |
| `-Q`, `--quant`, `--quantization FORMAT` | Choose one precision for a question or `show`. The choices are `int4`, `int8`, `fp4`, `mxfp4`, `nvfp4`, `fp6`, `fp8`, `mxfp8`, `fp16`, `bf16`, `fp32` and `unknown`. Case does not matter. OpenRouter receives the choice as `provider.quantizations`. |
| `--session NAME` | Save or resume a conversation. Use 1 to 64 ASCII letters, digits, dots, underscores or hyphens (53 characters maximum for groups). The names `.` and `..` are reserved. Omit `-s` and `--role` on follow-ups. |
| `-h`, `--help` | Show help. |
| `-v`, `--version` | Show the version. |

A session remembers its first model and instructions, and only complete answers are added to it. It does not remember a `:TAG` or `-p`; use `pin` when every round should use one provider. Answers go to standard output and are saved as `answers/<call_id>.md` in the state folder. Progress lines, the `answer file:` line and the final cost line go to standard error. If writing those messages fails, the answer and the cost record are still saved. A group question (`-g`) is the exception: standard output holds one block per member, each printed when that member finishes rather than as it is written.

</details>

<details>
<summary><b>Build script options</b></summary>

<br>

| Option | What it does |
| --- | --- |
| `--test` | Also build and run the offline self-tests before installing. |
| `--check` | Run the self-tests and also the formatting check (`cargo fmt`) and the Clippy lints, with warnings treated as errors. Needs the `rustfmt` and `clippy` components (`rustup component add rustfmt clippy`). |
| `--no-install` | Build (and test, with `--test` or `--check`) without installing. |
| `--with-skills` | Also link the skill for Claude Code and Codex ([details](#install-the-skill)). |
| `--bin-dir DIR` | Install the program into DIR instead of `~/.local/bin`. |
| `--global` | Use `sudo` to install or uninstall the binary in `/usr/local/bin`. Cannot be combined with `--bin-dir DIR`. |
| `--force` | Replace or remove a file the script cannot confirm it installed. Look at the file first. |
| `--fresh` | Throw away earlier build output (`cargo clean`) and build from scratch. |
| `--jobs N` | Number of parallel build jobs (default: number of CPUs). |
| `--uninstall` | Remove the program and skill links without building. |
| `--delete` | Delete any `openrouter-cli` files or symlinks in `~/.local/bin` and `/usr/local/bin`. Use this option on its own. Removing the system copy requires `sudo`. |
| `--no-skill` | With `--uninstall`, leave the skill links in place. |
| `-h`, `--help` | Show help. |

Each build run writes a log to `build/logs/build-<UTC time>-<unique>.log`, and `build/logs/latest.log` always points to the newest one. Cargo keeps its build output in `target/`.

Running `sudo ./build.sh` also defaults to `/usr/local/bin/`.

Next to the program, the installer keeps a small receipt, `.openrouter-cli.sha256`, so later upgrades and uninstalls know which file is theirs. Unknown files and symlinks need `--force`. Folders and other special files are always refused. Skill files are never replaced. An install from before receipts existed may need `--force` after you have checked the file. With `--global`, Cargo and any skill installation run under your account. Use `./build.sh --global --uninstall` to remove the global installation.

</details>

<details>
<summary><b>Settings</b></summary>

<br>

Settings are optional. The settings file lives at `$XDG_CONFIG_HOME/openrouter-cli/config.env`, or `~/.config/openrouter-cli/config.env` when `XDG_CONFIG_HOME` is not set. To create it from the included template without overwriting an existing file, run this from the cloned folder:

```bash
config_base="${XDG_CONFIG_HOME:-}"
case "$config_base" in /*) ;; *) config_base="$HOME/.config" ;; esac
install -d -m 700 "$config_base/openrouter-cli"
(umask 077; set -C; cat .env.example > "$config_base/openrouter-cli/config.env")
```

Then edit the file. Exported environment variables with the same names do **not** override it. `OPENROUTER_API_KEY` is not a setting: it belongs in the environment, and is refused in this file.

| Setting | Default | Meaning |
| --- | --- | --- |
| `OPENROUTER_CLI_BASE_URL` | `https://openrouter.ai/api/v1` | API address. Change only for an OpenRouter regional domain. |
| `OPENROUTER_CLI_APP_REFERER` | empty | Optional app link sent to OpenRouter. Empty sends none. |
| `OPENROUTER_CLI_APP_TITLE` | `openrouter-cli` | App name shown in your OpenRouter activity. |
| `OPENROUTER_CLI_APP_CATEGORIES` | `cli-agent` | App category sent to OpenRouter. |
| `OPENROUTER_CLI_DEFAULT_EFFORT` | `high` | Effort used when `-e` is not given. |
| `OPENROUTER_CLI_MAX_OUTPUT_TOKENS` | `64000` | Output budget, thinking included, capped at each model's limit. It is a fixed number because a model's listed maximum is often a placeholder, and some models switch to a multi-part reply mode above their real per-answer limit. `show` prints the budget a model gets. |
| `OPENROUTER_CLI_PRIVACY` | `zdr` | Default privacy mode. |
| `OPENROUTER_CLI_CATALOG_TTL_HOURS` | `24` | Hours before the cached model list is refreshed. |
| `OPENROUTER_CLI_IDLE_TIMEOUT_SECONDS` | `300` | Give up when no data is sent or received for this long. |
| `OPENROUTER_CLI_TOTAL_TIMEOUT_SECONDS` | `3600` | Longest a single question may take. |
| `OPENROUTER_CLI_MAX_FILE_BYTES` | `1048576` | Largest single attached file (1 MiB). |
| `OPENROUTER_CLI_MAX_INPUT_BYTES` | `4194304` | Largest total input per question (4 MiB). |

The API address must use HTTPS; plain HTTP is allowed only for exact local loopback addresses used in testing. Addresses with user names, queries or fragments are refused, and so are header settings containing control characters. A key in the settings file is refused; store it with `login` or `auth set`, then delete the old line without displaying it.

</details>

<details>
<summary><b>Where files are stored</b></summary>

<br>

| What | Where |
| --- | --- |
| Settings | `$XDG_CONFIG_HOME/openrouter-cli/config.env`, or `~/.config/openrouter-cli/config.env` |
| Everything else | `$XDG_STATE_HOME/openrouter-cli/`, or `~/.local/state/openrouter-cli/` |
| Cost log | `costs.jsonl` inside that state folder |

The state folder holds `catalog.json` (cached model list), `models.json` (nicknames), `providers.json` (providers saved with `pin`), `groups.json` (groups), `credentials/` (encrypted keys), `answers/`, `sessions/`, `group-sessions/` (one marker per group conversation) and `locks/`. Builds older than `pin` and `group` leave `providers.json` and `groups.json` untouched but do not use them.

Relative `XDG_*` values are ignored, and `HOME` must be an absolute path when it is needed. Reading settings never creates folders. Folders are private to you (mode 700) and files the program creates are too (mode 600).

A saved session can be up to 128 MiB, and stored encrypted key data up to 64 KiB. If saving a session fails before the old file is replaced, the old session is kept and the answer is still saved on its own. If the replacement succeeds but the final disk sync fails, the message says the save may not be durable.

The cost log records each paid question *before* it is sent, then its generation ID, result and final cost. Damaged lines in the log are reported, and the valid records are still used. Records without a generation ID may stay unresolved; check `account activity` for those.

</details>

<details>
<summary><b>Moving from an older checkout</b></summary>

<br>

Older versions kept their settings in a `.env` file and their data in a `state/` folder inside the checkout. To keep using them where they are, set an absolute path:

```bash
OPENROUTER_CLI_HOME=/absolute/path/to/old/checkout
export OPENROUTER_CLI_HOME
```

A relative path is an error. The cost log stays in the normal state folder either way, and nothing is moved automatically.

To move the files instead, on the same computer:

1. Stop any running questions and make a private backup.
2. Copy the old `.env` to the new `config.env` path, and the contents of the old `state/` to the new state folder. Never overwrite or merge a file that already exists there, especially the cost log, keys, sessions or nicknames. Keep ownership and private permissions.
3. Unset `OPENROUTER_CLI_HOME`, then check `openrouter-cli status` and `openrouter-cli list`.
4. Keep the old files until you are sure everything works.

Encrypted keys only open for the same user on the same computer. On a new computer, sign in again instead of copying them.

</details>

<details>
<summary><b>Colors</b></summary>

<br>

Help text and the sign-in steps use your terminal's colors. Set `NO_COLOR` to any nonempty value to turn color off; it wins over everything else. Set `CLICOLOR_FORCE=1` to keep color on when output is piped. Piped help is wrapped to `COLUMNS` characters, or 80 when that is not set.

</details>

<details>
<summary><b>Proxies</b></summary>

<br>

The program follows the usual proxy variables. For the HTTPS address it reads `https_proxy`, then `HTTPS_PROXY`, then `all_proxy`, then `ALL_PROXY`, and uses the first one that is set. The value is a proxy address such as `http://proxy.example:3128` or `socks5h://127.0.0.1:9050`; HTTP and SOCKS 4, 4a, 5 and 5h proxies work. For an `https://` proxy, the client verifies the proxy certificate before sending CONNECT. Both versions rejected an untrusted certificate in testing. A successful connection through a trusted HTTPS proxy still needs verification.

`no_proxy` (or `NO_PROXY`) lists hosts to reach directly, separated by commas. A name also covers its subdomains. An address is written without brackets and may be a range such as `10.0.0.0/8`. A `*` on its own covers everything. Put a comma between entries: after two entries separated only by a space, the rest of the list is not read, as in earlier versions.

When a proxy is set, every request goes through it or fails. A value the program cannot use stops the request with a message naming the variable; it never falls back to a direct connection.

</details>

<details>
<summary><b>How it is built</b></summary>

<br>

`openrouter-cli` is written in Rust (2024 edition) and builds with Cargo; Rust 1.99 is the oldest version it accepts, because it has not been built or tested with an older one. The program's own code contains no `unsafe` code, and the build refuses any. Building also needs a C compiler for the cryptography library, plus Bash, GNU coreutils, `readelf` and `ldd` for the build script.

With Cargo's default settings the program runs on any x86-64 processor, and the cryptography code picks faster instructions when the processor has them. `build.sh` adds no processor-specific options; if your own `RUSTFLAGS` or Cargo configuration sets a target CPU or target features, the build follows them and may not run on older processors. Release builds use full optimization and link-time optimization. TLS (rustls, with the *ring* cryptography library) is compiled into the program, so it needs no OpenSSL; it trusts the same certificate authorities as the rest of your system. The only libraries it loads are the C runtime ones your system already has (glibc and `libgcc_s`), and the build checks that: it refuses a program with any other shared dependency, an embedded RPATH or RUNPATH, a fixed load address, lazy symbol binding or an executable stack. A program built on one computer runs on another whose glibc is the same version or newer. Compiler warnings are shown but do not stop a normal build, so a newer compiler cannot keep you from installing; `--check` treats them as errors.

Versions before 0.1.15 were written in C++ and also carried the Intel CET compatibility marking (IBT and shadow stack). Stable Rust cannot produce that marking yet, so this version does not carry it.

At run time, saving a key or using a saved one also needs `systemd-creds` on your `PATH` and a working systemd user credential service. A recent systemd version alone does not guarantee that, for example inside a container.

#### Save a key on Debian 12

Debian 12 has systemd 252, where only root can use `systemd-creds`. If your account has *passwordless* `sudo`, this helper encrypts keys through it, from the project folder:

```bash
install -Dm755 extras/systemd-creds ~/.local/bin/systemd-creds
```

`~/.local/bin` must come before `/usr/bin` on your `PATH`. Then run `openrouter-cli login` as usual. Keys are encrypted with a key that only root can read, but any program running as you can also use that `sudo` access to decrypt them. To undo it, run `openrouter-cli logout` and delete `~/.local/bin/systemd-creds`.

Development used Rust 1.99 on Arch Linux with systemd 262.

**For contributors.** `./build.sh --check --no-install` runs every check without installing.

</details>

## License

Released under the [MIT License](LICENSE). Copyright 2026 Jeff Hollis. The licenses of the libraries it uses are listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
