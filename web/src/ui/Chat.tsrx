// The page shown: its items (a part's rows each, or an agent's entry),
// then what streams, in a list that keeps to its end as it grows while
// it is at its end (within 120px). A page shown anew (another chat, tab
// or the overview) starts at its end.

import { memo, useLayoutEffect, useMemo, useRef } from 'octane';
import * as model from '../model.ts';
import type { Row } from '../model.ts';
import * as store from '../store.ts';
import { keyRows, RowView } from './Rows.tsrx';

const FOLLOW = 120;

function stickToEnd(el: HTMLDivElement | null, atEnd: boolean) {
  if (el && atEnd) el.scrollTop = el.scrollHeight;
}

export function Chat() @{
  const ui = store.useUi();
  const m = ui.model;
  const { parts, turn, whole, nodes, open, minds, fold, page, pages, head, state } = m;
  const shown = ui.shown;
  // each item keyed by its chat too: another's chat never shows in its rows
  const items = useMemo(() =>
    model
      .body({ head, state, parts, turn, fold, nodes, whole, open, live: [], minds, pages, page })
      .map((it) => ({ ...it, key: `${shown}:${it.key}` })),
  );
  const tail = model.tail(m);
  const box = useRef<HTMLDivElement | null>(null);
  const inner = useRef<HTMLDivElement | null>(null);
  const atEnd = useRef(true);
  // the page shown: one shown anew starts at its end
  const view = `${shown}\n${page ?? ''}\n${fold ? 'fold' : ''}`;
  const viewed = useRef(view);

  // what grows (rows, images loading) keeps the end in view
  useLayoutEffect(() => {
    const el = inner.current;
    if (!el) return;
    const stick = () => stickToEnd(box.current, atEnd.current);
    stick();
    const observer = new ResizeObserver(stick);
    observer.observe(el);
    return () => observer.disconnect();
  });

  useLayoutEffect(() => {
    void items;
    void tail;
    if (viewed.current !== view) {
      viewed.current = view;
      atEnd.current = true;
    }
    stickToEnd(box.current, atEnd.current);
  });

  <div
    ref={box}
    class="min-h-0 flex-1 overflow-y-auto"
    onScroll={() => {
      const el = box.current!;
      atEnd.current = el.scrollHeight - el.scrollTop - el.clientHeight < FOLLOW;
    }}
  >
    <div ref={inner} class="mx-auto flex w-full max-w-[680px] flex-col gap-5 px-5 pt-6 pb-8 sm:px-7">
      @for (const it of items; key it.key) {
        <Item rows={it.rows} chat={shown} now={ui.now} />
      }
      @for (const entry of keyRows(tail); key entry.id) {
        <RowView row={entry.item} chat={shown} now={ui.now} />
      }
    </div>
  </div>
}

/** A part's rows: drawn again only when they change. */
const Item = memo(
  function Item(props: { rows: Row[]; chat: string; now: number }) @{
    <div class="flex flex-col gap-4">
      @for (const entry of keyRows(props.rows); key entry.id) {
        <RowView row={entry.item} chat={props.chat} now={props.now} />
      }
    </div>
  },
  (a, b) => a.chat === b.chat && a.now === b.now && JSON.stringify(a.rows) === JSON.stringify(b.rows),
);
