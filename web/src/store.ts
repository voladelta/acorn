// Store
// =====
// Shared chat, connection, composer and clock.
// One state, never changed in place; components read it with `useUi`,
// and the acts below make it anew.
//
// The chat shown is in step with its engine, or stale: events were lost,
// or a command asking for what it shows failed. Stale, it asks for it all
// anew (`model.resync`): at once if events were lost, else once the
// server is reached again.

import { useSyncExternalStore } from 'octane';
import { selectSpan } from './guide.ts';
import * as link from './link.ts';
import * as model from './model.ts';
import type { Act, Model } from './model.ts';
import type { ChatInfo, Command, Event } from './wire.ts';

/** A file waiting to go (an image, a video, a sound, a PDF): its bytes in
 * base64, a URL to show it, its name, and whether it is an image. */
export interface Pic {
  b64: string;
  url: string;
  name: string;
  image: boolean;
}

/** What may be attached: images, videos, sounds, PDFs. */
export const ATTACHABLE = 'image/*,video/*,audio/*,application/pdf';
const attachable = (type: string) => /^(image|video|audio)\//.test(type) || type === 'application/pdf';
/** The most bytes a file attached may have. */
const MOST = 50 << 20;

export interface Ui {
  model: Model;
  chat: ChatInfo;
  guide: boolean;
  down: string | null;
  toast: string | null;
  draft: string;
  draftSeq: number;
  pics: Pic[];
  now: number;
}

let ui: Ui = {
  model: model.empty(),
  chat: { id: '', name: 'Acorn', about: 'General assistant' },
  guide: false,
  down: null,
  toast: null,
  draft: '',
  draftSeq: 0,
  pics: [],
  now: Date.now(),
};

let pendingSelection: [number, number] | null = null;

/** Take any selection range queued by `prefill`, clearing it once read. */
export function takeSelection(): [number, number] | null {
  const next = pendingSelection;
  pendingSelection = null;
  return next;
}

/** Fill the composer with `text`, queue selection of `highlight` (or the end),
 * and close the Field guide without sending automatically. */
export function prefill(text: string, highlight?: string) {
  pendingSelection = selectSpan(text, highlight);
  set({ draft: text, draftSeq: ui.draftSeq + 1, guide: false });
}

const subs = new Set<() => void>();

function subscribe(f: () => void) {
  subs.add(f);
  return () => subs.delete(f);
}

export const get = () => ui;

export function set(next: Partial<Ui>) {
  ui = { ...ui, ...next };
  for (const f of subs) f();
}

/** The window's state, read in a component. */
export const useUi = () => useSyncExternalStore(subscribe, get, get);

/** A person's act, done: whether what it sent got there. */
export const act = (a: Act) => then(model.act(ui.model, a));

let stale = false;

/** A command to the shown chat's engine: whether it got there. One that
 * asks for what is shown, failing, leaves the chat stale. */
export function send(cmd: Command): Promise<boolean> {
  const sent = link.send(ui.chat.id, cmd);
  if (typeof cmd !== 'object' || !('Say' in cmd)) {
    void sent.then((ok) => {
      if (!ok) stale = true;
    });
  }
  return sent;
}

function then({ m, cmds, notes }: model.Then): Promise<boolean> {
  if (m !== ui.model) set({ model: m });
  if (notes.length) note(notes[notes.length - 1]);
  return Promise.all(cmds.map(send)).then((oks) => oks.every(Boolean));
}

/** The chat shown, asked for anew. */
function resync() {
  stale = false;
  if (ui.chat.id) void then(model.resync(ui.model));
}


function hello(chat: ChatInfo) {
  if (chat.id === ui.chat.id) return;
  stale = false;
  set({ chat, model: model.empty() });
  void send('Attach');
}

export const back = () => act({ t: 'home' });

export function say(text: string, images: string[]): Promise<boolean> | null {
  if ((!text.trim() && !images.length) || !ui.chat.id) return null;
  return act({ t: 'send', text, images });
}

export function openName(name: string) {
  void act({ t: 'goto', name });
}

let noteTimer: ReturnType<typeof setTimeout> | undefined;

/** A note, shown a while; null: none. */
export function note(text: string | null) {
  set({ toast: text });
  clearTimeout(noteTimer);
  if (text !== null) noteTimer = setTimeout(() => set({ toast: null }), 6000);
}

function hear(id: string, ev: Event) {
  if (id === ui.chat.id) void then(model.hear(ui.model, ev));
}

/** The server reached again (null), or why not: a stale chat asked for
 * anew once it is. */
function reach(down: string | null) {
  set({ down });
  if (down === null && stale) resync();
}

/** Files join those waiting, read as base64: images, videos, sounds and
 * PDFs, each of 50 MB at most. Those skipped, or that fail to read, are
 * told in one note; the rest still join. */
export async function addPics(files: Iterable<File>) {
  const pics: Pic[] = [];
  const skipped: string[] = [];
  for (const f of files) {
    if (!attachable(f.type)) {
      skipped.push(`${f.name}: unsupported file type.`);
      continue;
    }
    if (f.size > MOST) {
      skipped.push(`${f.name}: exceeds the 50 MB attachment limit.`);
      continue;
    }
    let b64: string;
    try {
      b64 = await new Promise<string>((ok, no) => {
        const r = new FileReader();
        r.onload = () => ok(String(r.result).replace(/^data:[^,]*,/, ''));
        r.onerror = () => no(r.error);
        r.readAsDataURL(f);
      });
    } catch (err) {
      skipped.push(`${f.name}: ${err instanceof Error ? err.message : String(err)}`);
      continue;
    }
    pics.push({ b64, url: URL.createObjectURL(f), name: f.name, image: f.type.startsWith('image/') });
  }
  if (pics.length) set({ pics: [...ui.pics, ...pics] });
  if (skipped.length) note(skipped.join(' '));
}

export function dropPic(k: number) {
  URL.revokeObjectURL(ui.pics[k]?.url ?? '');
  set({ pics: ui.pics.filter((_, i) => i !== k) });
}

/** The draft and the images waiting, said: gone from the box once sent,
 * back in it (before what was written since) if they may not have got
 * there. */
export async function submit() {
  const { draft, pics } = ui;
  const sent = say(draft, pics.map((p) => p.b64));
  if (!sent) return;
  set({ draft: '', pics: [] });
  if (await sent) {
    for (const p of pics) URL.revokeObjectURL(p.url);
    return;
  }
  set({ draft: ui.draft ? `${draft}\n\n${ui.draft}` : draft, pics: [...pics, ...ui.pics] });
  note("Your message may not have got there: it's back in the box.");
}

/** The tabs, the next one shown (Ctrl+Tab). */
export function nextTab() {
  const tabs = model.tabs(ui.model);
  const at = tabs.indexOf(ui.model.page);
  void act({ t: 'goto', name: tabs[(at + 1) % tabs.length] });
}

export function start(): () => void {
  const stop = new AbortController();
  void link.listen({ hello, hear, lost: resync, reach }, stop.signal);
  const tick = setInterval(() => set({ now: Date.now() }), 60_000);
  return () => {
    stop.abort();
    clearInterval(tick);
  };
}
