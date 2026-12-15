import { useState } from 'react';
import type { Effort, ModelInfo } from '@/lib/models';
import { resolveModelChoice, type ModelPreference } from '@/lib/model-choice';

/** Store choices independently for every engine, and remember the last effort for each model. */
export function useModelChoice(models: ModelInfo[], defaultModel: string | null | undefined, scope = 'local') {
  const [choices, setChoices] = useState<Record<string, ModelPreference>>({});
  const preference = choices[scope];
  const choice = resolveModelChoice(models, defaultModel, preference);
  function chooseModel(next: ModelInfo) {
    if (!models.some(model => model.id === next.id)) return;
    setChoices(previous => ({ ...previous, [scope]: { modelId: next.id, efforts: previous[scope]?.efforts ?? {} } }));
  }
  function setEffort(effort: Effort) {
    if (!choice.model?.efforts.includes(effort)) return;
    setChoices(previous => ({ ...previous, [scope]: { modelId: choice.modelId, efforts: { ...previous[scope]?.efforts, [choice.modelId]: effort } } }));
  }
  return { ...choice, setEffort, chooseModel };
}
