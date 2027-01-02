# Acorn interface model

## One conversation

Acorn is the assistant. The browser and a paired Telegram bot lead to the same ongoing chat. A message sent during a turn cuts in. The composer always addresses Acorn, including while you inspect a freelancer’s log. The Field guide offers example prompts; choosing one fills the composer without sending.

The header identifies Acorn and shows connection, import and spending information. The chat shows recent messages in full. Older messages fold into blocks; opening a block reveals its halves down to individual messages. Pinned messages remain in Acorn’s view. The footer holds the latest pin, attachments, the composer and a wrapping, scrollable row of tabs.

| Action | How |
|---|---|
| Send / insert a newline | Enter / Shift+Enter |
| Open the Field guide | `?` outside the composer, or Cmd/Ctrl+/ |
| Toggle overview | Cmd/Ctrl+Shift+F |
| Inspect a freelancer | Click its report name or live tab |
| Cycle tabs | Ctrl+Tab where the browser permits it |
| Return to chat | Esc or click Acorn |

## Roles and freelancers

A **role** is a reusable preset, not a conversation. Ask Acorn to save, list or remove one. A preset contains a name, a short description and instructions, plus optional model and reasoning effort and a context setting. Max is the initial thoughtful expert. Removing a role changes future delegations, never an existing log.

A **freelancer** is a named worker with a persistent log. For example:

1. “Save a role named Vera that edits for clarity and preserves quotations.”
2. “Have two Veras review these chapters in parallel.” Acorn gives each a brief. They appear as Vera and Vera-2, with separate tabs and work directories.
3. “Tell Vera-2 to check the captions too.” Acorn can interrupt a running freelancer or resume a completed one. “Fire Vera” stops that job.
4. Each report enters Acorn’s chat. Its name opens a read-only log. A completed freelancer leaves the live tabs once you leave its page; the report still opens it. Telegram carries Acorn’s reply rather than the raw report.

## What each participant sees

Acorn reads its chat, summaries, facts, notebook and pins. Its default search excludes freelancer logs. On request, Acorn can search those logs explicitly, optionally choosing one name, or open a log by name. A report already delivered to Acorn is part of Acorn’s own chat.

A freelancer starts with a **brief** and sees its own messages. Explicit **chat** context adds a snapshot of Acorn’s view, not continued access to it. In either mode search, unfold and date operate only on that freelancer’s messages. These are memory-tool boundaries, not a filesystem sandbox.

## Persistence and recovery

The configured chat ID locates one `chat.db`. On startup Acorn resumes interrupted work and reloads each freelancer’s saved settings. Timers now wake this same chat. Old separate assistant directories are not opened or deleted. The client attaches to the chat returned by `/api/hello`; after a gap in the event stream it requests current state again. A failed send restores the draft and attachments for review.
