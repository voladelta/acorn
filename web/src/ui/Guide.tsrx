// Field guide
// ===========
// A slim paper-and-ink drawer surfacing Acorn's hidden capabilities without
// adding chrome to the conversation: live Overview toggle, a shuffleable
// "unexpected trick" spotlight, a scannable phrasebook of click-to-prefill
// recipes, and keyboard shortcuts.

import ArrowUpRight from '@octanejs/lucide/icons/arrow-up-right';
import GitBranch from '@octanejs/lucide/icons/git-branch';
import Layers from '@octanejs/lucide/icons/layers';
import Shuffle from '@octanejs/lucide/icons/shuffle';
import X from '@octanejs/lucide/icons/x';
import { Button } from '@octanejs/shadcn/base-ui/Button';
import { cn } from '@octanejs/shadcn/cn';
import { useState } from 'octane';
import { GROUPS, SHORTCUTS, SURPRISES } from '../guide.ts';
import * as store from '../store.ts';

export function Guide() @{
  const ui = store.useUi();
  const [idx, setIdx] = useState(0);
  const overview = ui.model.fold !== null;
  const spot = SURPRISES[idx % SURPRISES.length];

  const close = () => store.set({ guide: false });
  const nextSpot = () => setIdx((idx + 1) % SURPRISES.length);

  @if (ui.guide) {
    <div class="fixed inset-0 z-40 flex justify-end">
      <div class="fixed inset-0 bg-foreground/12 backdrop-blur-[1px]" onClick={close} aria-hidden="true" />
      <aside
        role="dialog"
        aria-label="Field guide"
        class="relative z-10 flex h-dvh w-[392px] max-w-[100vw] flex-col border-l border-border bg-background text-foreground shadow-2xl"
      >
        <div class="flex h-[52px] shrink-0 items-center justify-between border-b border-border px-5">
          <div class="flex items-baseline gap-2.5">
            <h2 class="font-serif text-[17px] font-medium tracking-[-0.01em]">Field guide</h2>
            <span class="text-[12px] text-muted-foreground">Words do the work</span>
          </div>
          <Button
            variant="ghost"
            size="icon"
            className="text-muted-foreground hover:text-foreground"
            aria-label="Close field guide"
            onClick={close}
          >
            <X class="size-4" />
          </Button>
        </div>

        <div class="flex-1 overflow-y-auto px-5 py-4">
          <div class="flex flex-col gap-5">
            <section class="grid grid-cols-2 gap-2">
              <button
                type="button"
                onClick={() => {
                  void store.act({ t: 'fold', on: !overview });
                  close();
                }}
                class={cn(
                  'group flex cursor-pointer flex-col gap-1.5 rounded-xl border p-3 text-left transition-colors',
                  overview
                    ? 'border-acorn-accent/45 bg-card'
                    : 'border-border bg-card hover:border-ring hover:bg-accent/35',
                )}
              >
                <div class="flex items-center justify-between gap-2">
                  <Layers class="size-3.5 text-acorn-accent" />
                  <span class="font-mono text-[10.5px] text-muted-foreground">⌘⇧F</span>
                </div>
                <div class="text-[13px] font-medium leading-tight">
                  {(overview ? 'Exit Overview' : 'Fold into Overview') as string}
                </div>
                <div class="text-[11.5px] leading-snug text-muted-foreground">
                  {(overview ? 'Return to full messages' : 'Zoom the chat into short notes') as string}
                </div>
              </button>

              <button
                type="button"
                onClick={() => store.prefill('Show me your memory tree')}
                class="group flex cursor-pointer flex-col gap-1.5 rounded-xl border border-border bg-card p-3 text-left transition-colors hover:border-ring hover:bg-accent/35"
              >
                <div class="flex items-center justify-between gap-2">
                  <GitBranch class="size-3.5 text-acorn-accent" />
                  <ArrowUpRight class="size-3.5 text-muted-foreground/60 transition-transform group-hover:translate-x-0.5 group-hover:-translate-y-0.5" />
                </div>
                <div class="text-[13px] font-medium leading-tight">Memory tree</div>
                <div class="text-[11.5px] leading-snug text-muted-foreground">See how past days fold together</div>
              </button>
            </section>

            <section class="rounded-xl border border-border bg-card p-3.5">
              <div class="flex items-center justify-between gap-2">
                <span class="text-[10.5px] font-medium tracking-[0.13em] uppercase text-acorn-accent">
                  {`Worth knowing · ${(idx % SURPRISES.length) + 1} / ${SURPRISES.length}`}
                </span>
                <button
                  type="button"
                  onClick={nextSpot}
                  class="flex cursor-pointer items-center gap-1 rounded-md px-1.5 py-0.5 text-[11.5px] text-muted-foreground transition-colors hover:bg-muted hover:text-foreground"
                >
                  <Shuffle class="size-3" />
                  <span>Another</span>
                </button>
              </div>
              <h3 class="mt-2 font-serif text-[15.5px] font-medium leading-snug">{spot.title as string}</h3>
              <p class="mt-1 text-[12.5px] leading-relaxed text-muted-foreground">{spot.body as string}</p>
              <button
                type="button"
                onClick={() => store.prefill(spot.prompt, spot.select)}
                class="mt-3 flex w-full cursor-pointer items-center justify-between gap-2 rounded-lg border border-border bg-background px-2.5 py-2 text-left transition-colors hover:border-ring hover:bg-muted/60"
              >
                <span class="truncate font-mono text-[11.5px] text-foreground">{spot.prompt as string}</span>
                <span class="shrink-0 text-[11px] font-medium text-acorn-accent">Try</span>
              </button>
            </section>

            <section class="flex flex-col gap-4">
              @for (const group of GROUPS; key group.title) {
                <div class="flex flex-col gap-1">
                  <h3 class="px-1 text-[10.5px] font-medium tracking-[0.13em] uppercase text-muted-foreground/80">
                    {group.title as string}
                  </h3>
                  <div class="flex flex-col divide-y divide-border/70 rounded-xl border border-border bg-card/60">
                    @for (const item of group.items; key item.prompt) {
                      <button
                        type="button"
                        onClick={() => store.prefill(item.prompt, item.select)}
                        class="group flex w-full cursor-pointer flex-col gap-0.5 px-3 py-2.5 text-left transition-colors first:rounded-t-xl last:rounded-b-xl hover:bg-muted/65"
                      >
                        <div class="flex items-center justify-between gap-2">
                          <span class="text-[12.5px] font-medium text-foreground">{item.label as string}</span>
                          <span class="text-[11px] text-muted-foreground opacity-0 transition-opacity group-hover:opacity-100">
                            Put in box
                          </span>
                        </div>
                        <span class="truncate font-mono text-[11.5px] text-muted-foreground">
                          {item.prompt as string}
                        </span>
                      </button>
                    }
                  </div>
                </div>
              }
            </section>

            <section class="flex flex-col gap-2.5 border-t border-border pt-3.5 text-[11.5px] text-muted-foreground">
              <p class="leading-relaxed">
                Drop or paste images, PDFs, Word, or PowerPoint files anywhere in the window to read or discuss them.
              </p>
              <div class="flex flex-wrap items-center gap-x-3.5 gap-y-1.5">
                @for (const s of SHORTCUTS; key s.keys) {
                  <span class="flex items-center gap-1.5">
                    <kbd class="rounded border border-border bg-muted/70 px-1.5 py-0.5 font-mono text-[10.5px] text-foreground">
                      {s.keys as string}
                    </kbd>
                    <span>{s.label as string}</span>
                  </span>
                }
              </div>
            </section>
          </div>
        </div>
      </aside>
    </div>
  }
}
