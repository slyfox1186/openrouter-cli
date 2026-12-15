---
description: Obtain evidence-backed approval from Kimi, Codex (ChatGPT Astra Sol 6.2), and DeepSeek while minimizing review rounds and API costs
argument-hint: "[task or focus]"
disable-model-invocation: true
allowed-tools:
  - Bash(codex exec --help)
  - Bash(codex exec -m * --sandbox read-only *)
  - Bash(openrouter-cli --help)
  - Bash(openrouter-cli --session *)
  - Bash(kimi-cli --help)
  - Bash(kimi-cli -m *)
  - Read(//tmp/PLAN_REVIEW/**)
  - Write(//tmp/PLAN_REVIEW/**)
  - Edit(//tmp/PLAN_REVIEW/**)
  - WebFetch(domain:learn.chatgpt.com)
  - WebFetch(domain:openrouter.ai)
  - WebFetch(domain:platform.kimi.ai)
  - WebSearch
---

Get three independent external reviewers to approve the same well-researched plan before changing, creating, or deleting any project file. Text after the command narrows the focus: $ARGUMENTS

## Primary objective: excellent input, fewer rounds, lower total API cost

Your responsibility is to obtain high-quality independent critique and a correct plan in the fewest reasonably necessary review rounds. There is NO fixed round limit. Continue for as many rounds as genuinely necessary, but make every paid call count. Never sacrifice correctness to obtain faster approval.

- Spend the effort locally FIRST. Read the code, trace behavior, verify assumptions, investigate alternatives, and anticipate reviewer objections before making external calls. Do not outsource basic investigation you can perform yourself.
- Optimize TOTAL review cost, not merely the input tokens in an individual request. Omitting essential source files, explanations, or evidence to save tokens is a false economy if it causes additional rounds. Include all decision-relevant evidence; exclude unrelated or redundant material.
- Before EVERY round, think like an independent reviewer with no prior knowledge of this task. Could you reconstruct the problem, understand the current implementation, evaluate the exact proposed changes, and identify regressions using only the supplied evidence? If not, improve the packet BEFORE calling any reviewer.
- Collect all three reviews before revising. Investigate and resolve ALL findings together, including interactions between proposed fixes. Perform another local self-review before resubmission. Do not send piecemeal responses or request another review while known, locally resolvable questions remain unanswered.
- If rounds are accumulating, identify why: missing files, weak explanations, incorrect assumptions, incomplete fixes, genuine technical disagreement, or transport failures. Correct the underlying problem instead of repeatedly asking for approval. Report persistent blockers; do not keep paying for identical requests that cannot make progress.

## Evidence required for every round, including follow-ups

Prepare a self-contained review packet containing:

- The User's actual objective, requirements, constraints, expected behavior, and acceptance criteria. Explain what is broken, why it matters, how to reproduce it, and what evidence supports the diagnosed cause. Clearly distinguish facts from hypotheses.
- The complete current plan, with exact repository-relative paths, functions, classes, or other symbols to modify. Explain existing behavior, proposed behavior, WHY each change is needed, alternatives considered, tradeoffs, and how the changes work together. Include proposed code, diffs, or precise pseudocode for nontrivial changes, clearly labeled as proposed and kept outside the project until approval.
- The ACTUAL COMPLETE CURRENT SOURCE FILES for every existing file the plan modifies or deletes, plus all unchanged files needed to evaluate the changes. Trace callers, callees, shared state, dependencies, interfaces, lifecycle, and integration boundaries. A filename, local path, summary, snippet, or proposed diff is NOT a substitute for the actual source file for a reviewer without repository access.
- Relevant existing tests, fixtures, schemas, configuration, dependency versions, reproduction steps, sanitized logs, baseline results, documentation, and proposed regression tests where they affect the decision. Include counterexamples, failure modes, concurrency and ordering cases where relevant, and evidence that challenges your preferred approach.
- On subsequent rounds, include ALL prior material objections, the evidence behind their resolution or rejection, what changed and why, and any remaining disputed points. Resend the complete current plan AND all relevant source files, even if unchanged. Never rely on session history to supply missing evidence.

Select files by technical relevance, not file size alone. Do not indiscriminately attach the entire repository. Check context limits with adequate reasoning/output headroom; if essential evidence cannot fit, use a verified full-content alternative or a genuinely separable review scope with final integration review. Never silently truncate or omit necessary files. Share only authorized task-relevant material; screen contents for secrets, credentials, private customer data, and other sensitive information. Never transmit `.env` contents or credential files. Stop if essential evidence cannot safely be supplied.

## Preferred reviewers and CLI discovery

Use these three preferred LLMs for every review round, independently and in parallel:
- Kimi via `kimi-cli`: prefer Kimi K3.1 Pro, effort `max`. Starting model IDs from the original command: `k3.1-pro`, then `kimi-k3.1-pro` if rejected.
- Codex via `codex exec`: use the latest available suitable Codex/ChatGPT review model, subject to the User's approval rule below. User-approved baseline as of 2026-11-26: ChatGPT Astra Sol 6.2 (`gpt-6.2-astra` in the original command), effort `xhigh`. Verify the exact CLI model ID.
- DeepSeek via `openrouter-cli`: use the latest available suitable DeepSeek review model, subject to the User's approval rule below. User-approved baseline as of 2026-12-14: `deepseek/deepseek-v4.1-flash-1214`, effort `high`.

Before the first paid review, run these local help commands to discover how to invoke the tools correctly:

```bash
kimi-cli --help
openrouter-cli --help
codex exec --help
```

Use the installed CLI help as the starting point for supported flags, attachments, stdin, sessions, and reasoning effort. Before the first paid review of EVERY task, actively check current model availability through supported model discovery and authoritative documentation: https://platform.kimi.ai/docs/models, https://learn.chatgpt.com/docs/models, and https://openrouter.ai/deepseek. Verify exact model IDs, attachment behavior, and input limits as needed. Use non-billable discovery where available; never guess flags or repeatedly spend API credits testing unsupported options.

**Mandatory User approval for model changes:** For Codex and DeepSeek, check whether a newer suitable model is actually available through the designated CLI, compared with the most recently User-approved model. If you discover one, STOP before making any further external review calls or implementing the plan. Tell the User the current model, the newer model and exact ID, why it may be preferable, and any known cost, context-limit, or capability differences. Ask whether to switch or keep the current approved model. Wait for an explicit decision; never automatically upgrade, downgrade, or substitute a model. This rule also applies if a newer model is discovered during a later review round. If no newer model is found and the approved model is verified available, proceed without asking. If availability cannot be established or the approved model is unavailable, report the limitation and ask before substituting. For Kimi, retain the preferred model and only try the stated alternate ID if it is verified to identify the same model; ask before using a different model. Never silently substitute a different provider or accept an unexpected fallback. Record the User's model decision for the remainder of the task, and verify and report the actual model and effort used. If the User authorizes a different model during review, obtain a fresh valid review from that reviewer using the complete current packet. Adapt the templates below to the installed CLI syntax.

**Codex** can inspect the local repository. Supply the full plan, context, and file inventory in its prompt and explicitly require it to open and inspect the actual listed files in the current working tree. Ensure supplemental evidence is readable; supply its contents directly if needed. Restrict it to authorized evidence and read-only execution:
`codex exec -m "$CODEX_MODEL" -c "model_reasoning_effort=$CODEX_EFFORT" --sandbox read-only -C "$REPO_ROOT" -o "$REVIEW" - < "$CODEX_PROMPT"`
Add `--skip-git-repo-check` outside a git repo if supported. If the model is rejected, stop and follow the mandatory User approval rule above; do not choose another model yourself.

**OpenRouter / DeepSeek** cannot read your local repository. Attach the plan, context, inventory, and ALL relevant actual files on EVERY call, using the verified repeated `-f` syntax:
`openrouter-cli --session "$ROUND_DEEPSEEK" -m "$DEEPSEEK_MODEL" --role review -e high --max-output-tokens 250000 "${OR_FILES[@]}" "$(cat "$PROMPT")"`

**Kimi** also requires actual file attachments on EVERY call:
`kimi-cli -m "$KIMI_MODEL" -e "$KIMI_EFFORT" --session "$ROUND_KIMI" -q - -f "${FILES[@]}" < "$PROMPT"`
Adapt `-f` to the installed CLI if it requires repeated flags. Check stderr for the actual model and reasoning mode; the original command warns of silent model fallback. Check that a fresh session reports `(0 earlier turns)` where supported.

Use fresh reviewer sessions each round to avoid stale, compressed, or duplicated history; include previous material findings and resolutions in the current packet. Run all three reviews independently in parallel and wait for all complete responses. Capture output, errors, and actual model/effort. If a tool is missing or a call fails twice, stop and report the problem; this is a transport failure rule, NOT a review-round limit. Retry only the failed reviewer if the packet is unchanged. Do not substitute tools, install, update, reconfigure, or run authentication commands. If effort is rejected, use the highest supported setting and report it. Follow normal permission prompts.

## Prepare and verify the review packet

Keep generated plans, prompts, context, inventories, and reviews in a unique `/tmp/PLAN_REVIEW/<TASK>/` directory with versioned uppercase filenames. For each round create `PLAN`, `CONTEXT`, and `INVENTORY` files, using those variables for their actual paths. The inventory lists every required evidence file, one absolute path per line, without comments or blank lines. Screen all files before transmission. Put the common review request and plan version in `PROMPT`; construct `CODEX_PROMPT` from that request plus the complete plan, context, and inventory.

Build both remote reviewers' attachments from the SAME inventory, rather than hand-selecting files for individual calls. Run this check and the reviewer commands in the same Bash invocation so the validated arrays are actually used:

```bash
mapfile -t EVIDENCE < "$INVENTORY" || exit 1
FILES=("$PLAN" "$CONTEXT" "$INVENTORY" "${EVIDENCE[@]}")
OR_FILES=()
for f in "${FILES[@]}"; do
  [[ -f "$f" && -r "$f" ]] || { echo "Missing or unreadable: $f" >&2; exit 1; }
  OR_FILES+=(-f "$f")
  printf '%s\n' "$f"
done
```

Before sending, reject an empty or incomplete evidence inventory for existing-code reviews. Compare the printed list against every proposed edit and relevant code path. Verify that each reviewer can receive and inspect the complete contents, with enough context for reasoning and output. Use the validated arrays (or their verified CLI-specific equivalent) in the actual calls. Record the file list and check delivery diagnostics. Missing, truncated, inaccessible, or stale required evidence invalidates approval; fix it before retrying. A successful CLI exit alone is not proof of sufficient evidence.

## Steps

1. Understand the User's goal and constraints. Ask only when a consequential ambiguity cannot be resolved from the available evidence.
2. Investigate the actual current code, including uncommitted changes. Reproduce the issue where practical, verify relevant documentation, and run applicable existing build, lint, and tests for a baseline without modifying project files. Ask before large or long runs and report any checks that cannot safely be run.
3. Write `PLAN_V1.md` and prepare the complete evidence packet described above. Perform a skeptical local review of your own plan: test its assumptions against actual code, consider alternatives and edge cases, and correct weaknesses. Check attachment completeness and input quality BEFORE spending API credits.
4. Ask each reviewer independently to inspect the actual supplied source and tests, challenge assumptions and proposed changes, identify concrete failures, suggest better or simpler alternatives, and find missing regression tests. Require file paths and relevant symbols or lines demonstrating actual source inspection. Request all material objections and missing evidence in one response, with supporting evidence, recommended fixes, and the tests needed. Require the plan version and exactly one final verdict line that starts with the reviewer's own model name: `MODEL NAME HERE - VERDICT: APPROVE` or `MODEL NAME HERE - VERDICT: CHANGES NEEDED`, with the model name in place of `MODEL NAME HERE`. Approve only when evidence is sufficient and no material issue remains. A generic approval, incorrect version, missing evidence, or missing/malformed verdict is not an approval.
5. Wait for all three responses. Verify every finding against the source, tests, or documentation. Accept valid suggestions; reject incorrect ones with specific evidence and reasoning. Obtain all missing evidence and investigate conflicting recommendations locally. Do not blindly follow a reviewer or decide by majority vote.
6. Consolidate all findings into one complete revision. Resolve every locally resolvable objection, explicitly document remaining disagreements, and self-review the revised approach. Save the next plan version, update the context and inventory, and resend the complete packet to all three. If relevant evidence changes, invalidate prior approvals. Continue until all three validly approve the SAME version with the SAME evidence. There is NO fixed round limit or requirement to stop after three or six rounds. Each further round must have a useful purpose and address the cause of prior objections. If you cannot make meaningful progress without unavailable evidence or a User decision, report the blocker rather than repeat identical paid calls. Never bypass unanimous approval.
7. Before editing, confirm the approved plan and reviewed source are still current. Implement the approved approach yourself. Add characterization or regression tests where needed; never weaken, skip, or delete tests just to pass. Material deviations require another complete review before implementation.
8. Do not commit, push, or add or upgrade dependencies without the User's approval.
9. Rerun relevant build, lint, and tests after the last edit. Verify acceptance criteria and fix root causes of failures.
10. Report the approved plan version, number of rounds and API calls, actual models and effort, evidence inventory, useful reviewer findings, rejected suggestions and reasons, changes made, and check results. Report token usage or API cost if reliably available, and explain why additional rounds were needed. State any unresolved limitations or lack of unanimous approval explicitly.

The governing rule: EXCELLENT INPUT EVERY TIME. Minimize unnecessary rounds and total API cost through thorough local preparation and complete relevant evidence, never by sacrificing review quality or correctness.
