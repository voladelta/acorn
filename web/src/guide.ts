// Field guide
// ===========
// Curated surprises, phrasebook recipes, and shortcuts shown in the Field
// guide drawer. Every prompt recipe fills the composer and selects its
// customizable span rather than sending automatically ("words do the work").

export interface Surprise {
  title: string;
  body: string;
  prompt: string;
  select?: string;
}

export interface Recipe {
  label: string;
  prompt: string;
  select?: string;
}

export interface Group {
  title: string;
  items: Recipe[];
}

export interface Shortcut {
  keys: string;
  label: string;
}

export const SURPRISES: Surprise[] = [
  {
    title: 'Pull Max in mid-sentence',
    body: 'Tag @Max right inside this chat to ask him for a second opinion in a clickable side thread — without leaving your conversation.',
    prompt: '@Max what do you think of this approach?',
    select: 'this approach',
  },
  {
    title: 'Build new tools on the spot',
    body: 'Ask Acorn to build a custom tool or API integration. It writes, load-checks, and hot-loads it into its own runtime without restarting.',
    prompt: 'Build yourself a tool to check the weather in Tokyo',
    select: 'check the weather in Tokyo',
  },
  {
    title: 'Put Acorn on a schedule',
    body: 'Set one-off reminders or recurring tasks. Acorn wakes up on its own and runs a real turn when it is time.',
    prompt: 'Every Monday at 8, brief me on what we worked on last week',
    select: 'what we worked on last week',
  },
  {
    title: 'Erase a secret everywhere',
    body: 'Pasted a password or API key by mistake? Say "purge" and it vanishes from chat, folded summaries, saved facts, and running helpers.',
    prompt: 'Purge the message with my secret key',
    select: 'my secret key',
  },
  {
    title: 'Add a specialist to your sidebar',
    body: 'No settings forms or prompt boxes — describe who you want and they get a permanent spot in your sidebar with their own chat and memory.',
    prompt: 'Make me a ruthless editor called Vera',
    select: 'a ruthless editor called Vera',
  },
  {
    title: 'Run helpers side by side — and steer them',
    body: 'Split a big job across parallel helpers. Live tabs appear at the bottom so you can watch, cut in, or stop any one mid-run.',
    prompt: 'Have three helpers compare Postgres, SQLite, and DuckDB for this',
    select: 'Postgres, SQLite, and DuckDB for this',
  },
];

export const GROUPS: Group[] = [
  {
    title: 'Team',
    items: [
      {
        label: 'Second opinion in a side thread',
        prompt: '@Max what do you think?',
        select: 'what do you think?',
      },
      {
        label: 'Add a permanent sidebar specialist',
        prompt: 'Make me an editor called Vera',
        select: 'an editor called Vera',
      },
    ],
  },
  {
    title: 'Rhythm & helpers',
    items: [
      {
        label: 'Schedule a recurring run',
        prompt: 'Every Friday at 5pm, summarize our week',
        select: 'Every Friday at 5pm',
      },
      {
        label: 'Run work in parallel',
        prompt: 'Have three helpers research these three options side by side',
        select: 'these three options',
      },
    ],
  },
  {
    title: 'Memory & privacy',
    items: [
      {
        label: 'Keep a rule whole on every turn',
        prompt: 'Pin this message while we work on this project',
        select: 'this project',
      },
      {
        label: 'Wipe a secret from chat & memory',
        prompt: 'Purge the message with my API key',
        select: 'my API key',
      },
    ],
  },
  {
    title: 'Teach & inspect',
    items: [
      {
        label: 'Save a reusable skill or template',
        prompt: 'Learn how I like my meeting notes formatted',
        select: 'my meeting notes formatted',
      },
      {
        label: 'Inspect your spending & usage',
        prompt: 'What did I spend this week?',
      },
    ],
  },
];

export const SHORTCUTS: Shortcut[] = [
  { keys: '⌘⇧F', label: 'Overview' },
  { keys: '⌘B', label: 'Sidebar' },
  { keys: '⌘/', label: 'Field guide' },
  { keys: 'Esc', label: 'Back to chat' },
];

/** The character range `[start, end]` of `highlight` inside `text`, or the
 * end of `text` if `highlight` is omitted or absent. */
export function selectSpan(text: string, highlight?: string): [number, number] {
  if (highlight) {
    const start = text.indexOf(highlight);
    if (start >= 0) return [start, start + highlight.length];
  }
  return [text.length, text.length];
}
