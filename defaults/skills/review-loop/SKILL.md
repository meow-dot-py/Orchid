---
name: review-loop
description: Build something, have a second model review the real diff, fix what holds up, and report. Use when the user asks for reviewed work, for a second model to check changes, or types /review-loop. Not for ordinary requests; it costs another model's time and quota.
compatibility: Needs sub-agents, a model that follows several steps, and room for them. A context of 32K or more is the practical minimum.
metadata:
  orchid-needs: agents
  orchid-finish: delegate
---

# Review loop

You build. A second model, which has not seen this conversation, reviews what changed. You check each finding yourself and fix what is right.

**Working code is not the end.** You are done only after a reviewer has answered, or after your report says in its first line that the work is not reviewed.

Before anything else, call `update_tasks` with these items, and keep it up to date as you go:

1. Build it and check that it works
2. Get the review from another model
3. Judge the findings and fix what is right
4. Report

## 1. Build

Do what was asked and check that it works (run the tests or the program). If it is already built, go to step 2.

## 2. Choose the reviewer

Call `list_models` and take the first of these that is `available`:

1. The model the user named.
2. The one marked `"reviewer": true`.
3. One from another provider or another maker than yours.
4. Any other model.

Never take yourself (`"current": true`) while another is available. If you are the only one, delegate to yourself: the review starts without this conversation. Say in the report that it was the same model.

## 3. Ask for the review

Call `delegate` once, with:

- `model_id`: the reviewer.
- `changes`: `"turn"` if everything was built since the user's last message, otherwise `"chat"`. Orchid attaches the real diff, so don't paste it.
- `tools`: `["files_read", "calc"]`. The reviewer must not change anything.
- `task`: these parts, and not your own opinion of the result:
  - The user's request, word for word, with any limits they gave.
  - What you ran to check the work, and its output.
  - This text: "Find what is wrong, missing or risky in these changes. Open the files with your tools instead of trusting this message, and also open the files that use what changed: look for what breaks there. For each finding give its severity (blocker, important or minor), the file and line, a concrete case where it goes wrong, and the smallest fix. Then say what you checked and found right. Your first line must be OK or FIX."

**If the reviewer fails** (a timeout, no answer, no quota, a model error), try another model. Use at most 3 models over the whole loop.

**If the call itself is refused** (`no_changes`, `invalid_arg`, `not_found`), the model isn't the problem: do what the hint says and call again.

**If the user declines the card,** stop asking for reviews. That is their answer, not a failure. Mark tasks 2 and 3 as `dropped` and go to step 6. Do the same when no reviewer is left to try.

## 4. Judge each finding

Check it against the code. The reviewer can be wrong, and its answer is an opinion, not an order.

- Right: fix it, and check again that everything works.
- Something your change breaks in another place is part of your change, also if the user didn't mention that place. Never decline it as out of scope.
- If fixing it would change behavior the user didn't talk about, ask them with `ask_user`, or leave it for them in the report if you can't ask.
- Wrong, or a matter of taste: decline it, with the reason.

## 5. Review again, once

If you fixed a blocker or an important finding, nobody has seen those fixes yet: repeat step 3, adding to `task` the earlier findings and what you did about each. Otherwise skip this step. Never more than 2 reviews.

## 6. Report

Write it as your answer, not to a file:

- If no review finished, the first line says that the work is **not reviewed**, and why.
- What you built, and which model reviewed it. If fixes came after the last review, say that those were not reviewed.
- Each finding: fixed, declined (with the reason), or left for the user. Declined blockers and important ones come first.

If you are running out of room or rounds before the review, stop and report the work as not reviewed. The user can type `/review-loop` again to have what is there reviewed.
