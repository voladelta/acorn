// Rows
// ====
// The chat as drawn (app/src/rows.rs): a block is a summary on the
// block's fill, its count of messages at its left (a click opens it into
// its halves); an open block, its bar over its halves in a frame; the
// user's words in a bubble at the right; a report framed, its agent's or
// assistant's name on its edge (a click: its page, or the thread); the
// assistant's words bare, as Markdown, a reply cut off ending so;
// thinking and notes faint; a tool call on its fill, its emoji and name
// first; a result as a file's lines, numbered, a diff's in green and red.

import { mergeProps } from '@octanejs/base-ui/merge-props';
import Markdown, { defaultUrlTransform } from '@octanejs/markdown';
import type { OctaneNode } from 'octane';
import remarkGfm from 'remark-gfm';
import * as callText from '../call.ts';
import type { Call } from '../call.ts';
import * as link from '../link.ts';
import type { Row } from '../model.ts';
import * as store from '../store.ts';
import { cutOff, linkNames, nameRuns, type Out, output, useHint, useText } from '../text.ts';
import type { Kind } from '../wire.ts';
import { Tip } from './Tip.tsrx';

/** Each tool's emoji; any other's is 🔧. */
const GLYPHS: Record<string, string> = {
  zoom: '🔍',
  date: '📅',
  list_skills: '🧰',
  load_skill: '🧰',
  bash: '⌨️',
  read: '📖',
  write: '📄',
  edit: '📝',
  web_search: '🌐',
  web_fetch: '🔗',
  luau: '🌙',
  delegate: '🤖',
  hire: '🤖',
  spawn: '🤖',
  tell: '💬',
  fire: '✋',
  stop: '✋',
  create_assistant: '🐿️',
  list_assistants: '👥',
  search_assistants: '👥',
  ask_assistant: '🗣️',
  pin: '📌',
  unpin: '📌',
  usage: '💵',
  import: '📥',
  export: '💾',
  tree: '🌳',
};

/** Pair each item with a stable key derived from its identity, disambiguating repeats. */
function withKeys<T>(items: T[], baseOf: (item: T) => string): { id: string; item: T }[] {
  const seen = new Map<string, number>();
  return items.map((item) => {
    const base = baseOf(item);
    const n = seen.get(base) ?? 0;
    seen.set(base, n + 1);
    return { id: n ? `${base}#${n}` : base, item };
  });
}

/** Pair each row with a stable key that survives streaming updates. */
export function keyRows(rows: Row[]): { id: string; item: Row }[] {
  return withKeys(rows, (row) =>
    row.t === 'sum' || row.t === 'box'
      ? `${row.t}:${row.seg[0]}+${row.seg[1]}`
      : row.t === 'use'
        ? `use:${row.spend.at}`
        : row.t === 'cap'
          ? `cap:${row.text}`
          : `msg:${row.kind}:${row.who}`,
  );
}

export function RowView(props: { row: Row; chat: string; now: number }) @{
  const r = props.row;
  @if (r.t === 'cap') {
    <p class="font-serif text-[14.5px] italic text-muted-foreground">{r.text as string}</p>
  } @else if (r.t === 'use') {
    <Tip
      tip={useHint(r.spend)}
      render={(p) => (
        <p {...p} class="-mt-1.5 w-fit font-mono text-xs tabular-nums text-muted-foreground/70">
          {useText(r.spend, props.now) as string}
        </p>
      )}
    />
  } @else if (r.t === 'sum') {
    <Tip
      tip={`${r.seg[1]} messages, summarized: click to open`}
      render={(p) => (
        <div
          {...mergeProps(p, {
            onClick: () => store.act({ t: 'open', seg: r.seg }),
            onKeyDown: (e: KeyboardEvent) => e.key === 'Enter' && store.act({ t: 'open', seg: r.seg }),
          })}
          role="button"
          tabIndex={0}
          class="group flex cursor-pointer flex-col gap-1 border-b border-border py-3 text-left transition-opacity first:border-t hover:opacity-80 sm:flex-row sm:items-baseline sm:gap-5"
        >
          <span class="shrink-0 font-mono text-[11px] tabular-nums text-muted-foreground sm:w-12">
            {`${r.seg[1]} msg`}
          </span>
          {r.call ? (
            <CallHead call={r.call} folded />
          ) : (
            <span class="flex-1 font-serif text-[15.5px] leading-[1.6]">{r.text as string}</span>
          )}
        </div>
      )}
    />
  } @else if (r.t === 'box') {
    <div class="flex flex-col gap-3 border-l border-border pl-4 sm:ml-12 sm:pl-5">
      <button
        type="button"
        class="cursor-pointer border-b border-border pb-1.5 text-left font-serif text-[13.5px] italic text-muted-foreground transition-colors hover:text-foreground"
        onClick={() => store.act({ t: 'shut', seg: r.seg })}
      >
        {r.text as string}
      </button>
      @for (const entry of keyRows(r.rows); key entry.id) {
        <RowView row={entry.item} chat={props.chat} now={props.now} />
      }
    </div>
  } @else {
    <Message kind={r.kind} who={r.who} text={r.text} call={r.call} images={r.images} chat={props.chat} />
  }
}

function Message(props: { kind: Kind; who: string; text: string; call: Call | null; images: string[]; chat: string }) @{
  const { kind, who, text } = props;
  @if (kind === 'user') {
    <div class="max-w-[85%] self-end rounded-2xl bg-muted px-4 py-2.5 sm:max-w-[540px]">
      <Plain text={text} />
      @if (props.images.length) {
        <Pictures chat={props.chat} names={props.images} />
      }
    </div>
  } @else if (kind === 'work') {
    <div class="flex flex-col gap-1 border-l-2 border-acorn-accent/60 py-0.5 pl-4">
      <button
        type="button"
        class="w-fit cursor-pointer text-[11px] font-medium tracking-[0.1em] uppercase text-muted-foreground transition-colors hover:text-foreground hover:underline"
        onClick={() => store.openName(who)}
      >
        {who as string}
      </button>
      <div class="font-serif text-[15.5px] leading-[1.65]">
        <Plain text={text} />
      </div>
    </div>
  } @else if (kind === 'tool') {
    const c = props.call ?? { name: '', head: text, blocks: [] };
    const blocks = withKeys(c.blocks, (b) => b.k || 'block');
    <div class="flex flex-col gap-1.5 border-l border-border pl-3.5">
      <CallHead call={c} />
      @for (const entry of blocks; key entry.id) {
        const b = entry.item;
        const outs = output(b.x);
        @if (outs.length === 1 && !outs[0].file) {
          <FileOut out={outs[0]} />
        } @else {
          <Framed name={b.k || null}>
            <pre class="font-mono text-[12.5px] leading-[19px] whitespace-pre-wrap break-words">{b.x as string}</pre>
          </Framed>
        }
      }
    </div>
  } @else if (kind === 'echo') {
    const outs = withKeys(output(text), (o) => `${o.file ? 'f' : 'd'}:${o.k}`);
    <div class="flex flex-col gap-2">
      @for (const entry of outs; key entry.id) {
        <FileOut out={entry.item} />
      }
    </div>
  } @else if (kind === 'mind' || kind === 'note') {
    const [said, cut] = cutOff(text);
    <div class="flex flex-col gap-1">
      @if (who) {
        <span class="text-[11px] font-medium tracking-[0.08em] uppercase text-muted-foreground/75">{who as string}</span>
      }
      <div class="md font-serif text-[14.5px] leading-[1.65] italic text-muted-foreground">
        <Md text={said} />
      </div>
      @if (cut) {
        <CutMark />
      }
    </div>
  } @else {
    const [said, cut] = cutOff(text);
    <div class="flex flex-col">
      <div class="md font-serif text-[16.5px] leading-[1.7]">
        <Md text={said} />
      </div>
      @if (cut) {
        <CutMark />
      }
      @if (props.images.length) {
        <Pictures chat={props.chat} names={props.images} big />
      }
    </div>
  }
}

/** Where a message cut in on what was being said or thought. */
function CutMark() @{
  <p class="font-serif text-[14.5px] italic text-muted-foreground">— cut off</p>
}

/** Links: an agent's name opens its page; any other, a new tab. */
const urlTransform = (url: string) => (url.startsWith('agent:') ? url : defaultUrlTransform(url));

function MdLink(props: { href?: string; children?: OctaneNode }) @{
  @if (props.href?.startsWith('agent:')) {
    const name = props.href.slice('agent:'.length);
    <a
      href="#"
      class="underline"
      onClick={(e: MouseEvent) => {
        e.preventDefault();
        store.openName(name);
      }}
    >
      {props.children}
    </a>
  } @else {
    <a href={props.href} target="_blank" rel="noreferrer" class="underline underline-offset-2">
      {props.children}
    </a>
  }
}

const components = { a: MdLink };

/** Markdown, each agent's name a link to its page. */
function Md(props: { text: string }) @{
  <Markdown remarkPlugins={[remarkGfm]} urlTransform={urlTransform} components={components} children={linkNames(props.text)} />
}

/** Text as it is: paragraphs and lines, each agent's name a link. */
function Plain(props: { text: string }) @{
  <p class="text-base leading-[1.55] whitespace-pre-wrap break-words">
    @for (const run of nameRuns(props.text); key run.at) {
      @if (run.name) {
        <button type="button" class="cursor-pointer underline" onClick={() => store.openName(run.name!)}>
          {run.text as string}
        </button>
      } @else {
        <span>{run.text as string}</span>
      }
    }
  </p>
}

/** A tool call's head: its emoji, its name in bold, then the call. */
function CallHead(props: { call: Call; folded?: boolean }) @{
  const c = props.call;
  const head = props.folded ? callText.line(c) : c.head;
  <p class="flex-1 font-mono text-[12.5px] leading-5 break-words whitespace-pre-wrap">
    <span class="text-[15px]">{`${GLYPHS[c.name] ?? '🔧'}  `}</span>
    <b>{`${c.name} `}</b>
    {head as string}
  </p>
}

/** Lines in a frame, a name on its top edge. */
function Framed(props: { name: string | null; children: OctaneNode }) @{
  <div class="flex flex-col gap-1 overflow-x-auto rounded-lg border border-border bg-muted/50 px-3 py-2">
    @if (props.name) {
      <span class="font-mono text-[11.5px] text-muted-foreground">{props.name as string}</span>
    }
    {props.children}
  </div>
}

/** A result's file: its lines numbered, a diff's marked and colored. */
function FileOut(props: { out: Out }) @{
  const o = props.out;
  @if (o.file) {
    const width = String(o.n + o.x.length).length;
    const lines = o.x.map((text, offset) => ({ line: o.n + offset, text }));
    <Framed name={o.k}>
      <pre class="font-mono text-[12px] leading-[19px]">
        @for (const l of lines; key l.line) {
          <span class="block">
            <span class="text-muted-foreground/70 select-none">{`${String(l.line).padStart(width)} `}</span>
            {l.text as string}
          </span>
        }
      </pre>
    </Framed>
  } @else {
    const width = String(Math.max(1, ...o.x.flat().map((l) => l.n))).length;
    const hunks = withKeys(o.x, (hunk) => (hunk[0] ? `${hunk[0].s}:${hunk[0].n}` : 'hunk'));
    <Framed name={o.k}>
      <pre class="font-mono text-[12px] leading-[19px]">
        @for (const entry of hunks; index h; key entry.id) {
          const lines = withKeys(entry.item, (l) => `${l.s}:${l.n}`);
          <span>
            @if (h > 0) {
              <span class="block text-muted-foreground/70">{'⋯'.padStart(width)}</span>
            }
            @for (const lineEntry of lines; key lineEntry.id) {
              const l = lineEntry.item;
              <span
                class={
                  l.s === '+'
                    ? 'block bg-diff-add-bg text-diff-add'
                    : l.s === '-'
                      ? 'block bg-diff-del-bg text-diff-del'
                      : 'block text-muted-foreground'
                }
              >
                <span class="text-muted-foreground/70 select-none">{`${String(l.n).padStart(width)} `}</span>
                {`${l.s}${l.x}`}
              </span>
            }
          </span>
        }
      </pre>
    </Framed>
  }
}

/** A message's images, each opened by a click. */
function Pictures(props: { chat: string; names: string[]; big?: boolean }) @{
  <div class="mt-2 flex flex-wrap gap-2">
    @for (const name of props.names; key name) {
      const url = link.image(props.chat, name);
      const media = link.mediaOf(name);
      @if (media === 'image') {
        <a href={url} target="_blank" rel="noreferrer">
          <img
            src={url}
            alt={name}
            loading="lazy"
            class={
              props.big
                ? 'max-h-[360px] max-w-full rounded-lg border object-contain'
                : 'h-[120px] w-[160px] rounded-lg border object-cover'
            }
          />
        </a>
      } @else if (media === 'video') {
        <video src={url} controls preload="metadata" playsInline class="max-h-[360px] max-w-full rounded-lg border bg-black" />
      } @else if (media === 'audio') {
        <audio src={url} controls preload="metadata" class="w-[320px] max-w-full" />
      } @else {
        <a
          href={url}
          target="_blank"
          rel="noreferrer"
          class="flex items-center gap-2 rounded-lg border bg-muted px-3 py-2 text-[13px] hover:bg-accent"
        >
          <span aria-hidden="true">📄</span>
          <span class="font-medium">{`${link.extOf(name).toUpperCase() || 'A'} file`}</span>
        </a>
      }
    }
  </div>
}
