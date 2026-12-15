import { Fragment } from 'react';
import { ChevronDown, Brain } from 'lucide-react';
import { defaultSupportedEffort, effortDescriptions } from '@/lib/model-choice';
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { InputGroupButton } from '@/components/ui/input-group';
import { effortLabels, models as defaultModels, type Effort, type ModelInfo } from '@/lib/models';

interface ModelSelectorProps {
  modelId: string;
  effort?: Effort;
  source?: string;
  onModelChange: (model: ModelInfo) => void;
  onEffortChange: (effort: Effort) => void;
  models?: ModelInfo[];
  disabled?: boolean;
}

export function ModelSelector({
  modelId,
  effort,
  onModelChange,
  onEffortChange,
  models = defaultModels,
  disabled = false,
  source = 'Local engine',
}: ModelSelectorProps) {
  const families = Array.from(new Set(models.map(item => item.family)));
  const current = models.find(item => item.id === modelId) ?? models[0];
  if (!current) return <span className="text-xs text-muted-foreground" title={source}>Engine default · no model catalog</span>;
  const selectedEffort = effort && current.efforts.includes(effort) ? effort : defaultSupportedEffort(current);
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-1">
      <DropdownMenu>
        <DropdownMenuTrigger
          render={
            <InputGroupButton
              type="button"
              variant="ghost"
              size="xs"
              disabled={disabled}
              aria-label={`Model: ${current.name}`}
              title={`${current.name} · ${source}`}
              className="max-w-44 min-w-0"
            />
          }
        >
          <span className="truncate">{current.name}</span>
          <ChevronDown aria-hidden="true" />
        </DropdownMenuTrigger>
        <DropdownMenuContent align="start" side="top" className="max-h-[50svh] w-64 overflow-y-auto">
          <DropdownMenuLabel>{source} · {models.length} models</DropdownMenuLabel>
          <DropdownMenuRadioGroup
            value={current.id}
            onValueChange={value => {
              const next = models.find(item => item.id === value);
              if (next) onModelChange(next);
            }}
          >
            {families.map((family, index) => (
              <Fragment key={family}>
                {index > 0 && <DropdownMenuSeparator />}
                <DropdownMenuGroup>
                  <DropdownMenuLabel>{family}</DropdownMenuLabel>
                  {models
                    .filter(item => item.family === family)
                    .map(item => (
                      <DropdownMenuRadioItem key={item.id} value={item.id}>
                        <span className="min-w-0 flex-1 truncate" title={item.name}>{item.name}</span>
                        <span className="text-[10px] text-muted-foreground">{item.id === current.id ? 'Selected' : item.efforts.length ? 'Thinking' : ''}</span>
                      </DropdownMenuRadioItem>
                    ))}
                </DropdownMenuGroup>
              </Fragment>
            ))}
          </DropdownMenuRadioGroup>
        </DropdownMenuContent>
      </DropdownMenu>

      {selectedEffort !== undefined ? (
      <DropdownMenu>
        <DropdownMenuTrigger
          render={
            <InputGroupButton
              type="button"
              variant="ghost"
              size="xs"
              disabled={disabled}
              aria-label={`Thinking effort: ${effortLabels[selectedEffort]}`}
              title="Thinking effort for the next message"
            />
          }
        >
          <Brain aria-hidden="true" />
          <span>Thinking: {effortLabels[selectedEffort]}</span>
          <ChevronDown aria-hidden="true" />
        </DropdownMenuTrigger>
        <DropdownMenuContent align="start" side="top" className="max-h-[50svh] w-64 overflow-y-auto">
          <DropdownMenuRadioGroup value={selectedEffort} onValueChange={value => { if (current.efforts.includes(value as Effort)) onEffortChange(value as Effort); }}>
            <DropdownMenuGroup>
              <DropdownMenuLabel>Thinking effort</DropdownMenuLabel>
              {current.efforts.map(level => (
                <DropdownMenuRadioItem key={level} value={level}>
                  <span className="flex min-w-0 flex-1 flex-col"><span>{effortLabels[level]}{level === defaultSupportedEffort(current) ? ' · Default' : ''}</span><span className="whitespace-normal text-[10px] text-muted-foreground">{effortDescriptions[level]}</span></span>
                </DropdownMenuRadioItem>
              ))}
            </DropdownMenuGroup>
          </DropdownMenuRadioGroup>
        </DropdownMenuContent>
      </DropdownMenu>
      ) : <span className="px-1 text-[11px] text-muted-foreground" title="The engine or provider does not advertise adjustable thinking effort. Managed providers may control it server-side.">Thinking: Provider default</span>}
    </div>
  );
}
