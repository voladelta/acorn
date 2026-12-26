// A hint shown as the pointer rests on what it explains: a shadcn
// tooltip (Base UI) whose trigger is rendered by the function given.

import type { HTMLProps } from '@octanejs/base-ui/types';
import { Tooltip, TooltipContent, TooltipTrigger } from '@octanejs/shadcn/base-ui/Tooltip';
import type { OctaneNode } from 'octane';

export function Tip(props: { tip: string; side?: 'top' | 'bottom' | 'left' | 'right'; render: (props: HTMLProps) => OctaneNode }) @{
  @if (!props.tip) {
    <>{props.render({})}</>
  } @else {
    <Tooltip>
      <TooltipTrigger render={props.render} />
      <TooltipContent side={props.side ?? 'top'} sideOffset={6} className="max-w-sm whitespace-pre-line">
        {props.tip as string}
      </TooltipContent>
    </Tooltip>
  }
}
