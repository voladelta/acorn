// The message box: Return sends (Shift+Return
// a new line); images, videos, sounds and PDFs come by the attach button,
// a paste or a drop. Sent while the assistant works, a message cuts in.

import { mergeProps } from '@octanejs/base-ui/merge-props';
import ArrowUp from '@octanejs/lucide/icons/arrow-up';
import Plus from '@octanejs/lucide/icons/plus';
import X from '@octanejs/lucide/icons/x';
import { Button } from '@octanejs/shadcn/base-ui/Button';
import { cn } from '@octanejs/shadcn/cn';
import { useEffect, useLayoutEffect, useRef } from 'octane';
import * as store from '../store.ts';
import { Tip } from './Tip.tsrx';

/** The field, to focus from elsewhere (a key typed on the page). */
export const field = { current: null as HTMLTextAreaElement | null };

export function Composer() @{
  const ui = store.useUi();
  const me = ui.chat;
  const files = useRef<HTMLInputElement | null>(null);
  const ref = useRef<HTMLTextAreaElement | null>(null);
  const ready = ui.draft.trim() !== '' || ui.pics.length > 0;

  useEffect(() => {
    field.current = ref.current;
    ref.current?.focus();
  });

  useLayoutEffect(() => {
    void ui.draft;
    void ui.draftSeq;
    const sel = store.takeSelection();
    if (sel && ref.current) {
      ref.current.focus();
      ref.current.setSelectionRange(sel[0], sel[1]);
    }
  });

  const submit = () => {
    void store.submit();
  };

  const onKeyDown = (e: KeyboardEvent) => {
    if (e.isComposing) return;
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault();
      submit();
    }
  };

  <div class="flex flex-col gap-2">
    @if (ui.pics.length) {
      <Attached pics={ui.pics} />
    }
    <div class="relative flex items-end gap-2.5">
      <Tip
        tip="Attach images, videos, sounds or PDFs"
        render={(p) => (
          <Button
            {...mergeProps(p, {
              className: 'mb-0.5 rounded-full text-muted-foreground hover:text-foreground',
              onClick: () => files.current?.click(),
            })}
            variant="ghost"
            size="icon"
            aria-label="Attach files"
          >
            <Plus class="size-4" />
          </Button>
        )}
      />
      <input
        ref={files}
        type="file"
        accept={store.ATTACHABLE}
        multiple
        hidden
        onChange={(e: Event) => {
          const input = e.currentTarget as HTMLInputElement;
          void store.addPics(input.files ?? []).catch((err) => store.note(String(err)));
          input.value = '';
        }}
      />
      <textarea
        ref={ref}
        rows={1}
        aria-label={`Message ${me.name}`}
        placeholder={`Write to ${me.name}…`}
        class="max-h-80 min-h-9 flex-1 resize-none bg-transparent py-1.5 font-sans text-[15.5px] leading-relaxed outline-none [field-sizing:content] placeholder:text-muted-foreground/60"
        value={ui.draft}
        onInput={(e: Event) => {
          const t = e.currentTarget as HTMLTextAreaElement;
          store.set({ draft: t.value });
        }}
        onKeyDown={onKeyDown}
        onPaste={(e: ClipboardEvent) => {
          const pics = [...(e.clipboardData?.files ?? [])].filter((f) => f.type.startsWith('image/'));
          if (pics.length) {
            if (!e.clipboardData?.getData('text')) e.preventDefault();
            void store.addPics(pics).catch((err) => store.note(String(err)));
          }
        }}
      />
      <Button
        variant="ghost"
        size="icon"
        className={cn(
          'mb-0.5 rounded-full transition-colors',
          ready ? 'bg-foreground text-background hover:bg-foreground/90 hover:text-background' : 'text-muted-foreground/45 hover:bg-transparent',
        )}
        aria-label="Send"
        onClick={submit}
      >
        <ArrowUp class="size-4" />
      </Button>
    </div>
  </div>
}

/** The files attached to the draft, each with a button to drop it. */
function Attached(props: { pics: store.Pic[] }) @{
  <div class="flex flex-wrap gap-2">
    @for (const p of props.pics; index k; key p.url) {
      <div class="group relative">
        @if (p.image) {
          <img src={p.url} alt={p.name} class="size-14 rounded-lg border object-cover" />
        } @else {
          <div title={p.name} class="flex h-14 max-w-[160px] items-center gap-1.5 rounded-lg border bg-muted px-2.5 text-xs">
            <span aria-hidden="true">📄</span>
            <span class="truncate">{p.name as string}</span>
          </div>
        }
        <button
          type="button"
          aria-label={`Drop ${p.name || `file ${k + 1}`}`}
          class="absolute -top-1.5 -right-1.5 flex size-5 cursor-pointer items-center justify-center rounded-full bg-foreground text-background"
          onClick={() => store.dropPic(k)}
        >
          <X class="size-3" />
        </button>
      </div>
    }
  </div>
}
