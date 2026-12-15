import type { Effort, ModelInfo } from './models';
import type { ThreadUsage } from './codex';

const levels: Effort[] = ['none', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max', 'ultra'];
export const effortDescriptions: Record<Effort, string> = {
  none: 'No explicit thinking effort', minimal: 'Minimum thinking', low: 'Less thinking, typically faster',
  medium: 'Balanced thinking', high: 'More thinking for complex work', xhigh: 'Extra thinking for difficult work',
  max: 'High-end thinking level', ultra: 'Highest named thinking level',
};
type CatalogModel = { id: string; model: string; displayName?: string; isDefault?: boolean; provider?: string; defaultReasoningEffort?: string; supportedReasoningEfforts?: { reasoningEffort: string }[] };
export function normalizeCatalog(data: CatalogModel[]): { models: ModelInfo[]; defaultModel: string } {
  const seen = new Set<string>();
  const entries = data.filter(entry => {
    if (!entry.id || seen.has(entry.id)) return false;
    seen.add(entry.id);
    return true;
  });
  const models: ModelInfo[] = entries.map(entry => {
    const efforts = levels.filter(level => entry.supportedReasoningEfforts?.some(option => option.reasoningEffort === level));
    const reported = levels.find(level => level === entry.defaultReasoningEffort);
    return { id: entry.id, name: entry.displayName || entry.model || entry.id, family: entry.provider || (entry.model || entry.id).split('-').slice(0, 2).join('-').toUpperCase(), efforts, defaultEffort: reported && efforts.includes(reported) ? reported : efforts[0] ?? 'medium' };
  });
  return { models, defaultModel: entries.find(entry => entry.isDefault)?.id || models[0]?.id || '' };
}
export function defaultSupportedEffort(model: ModelInfo): Effort | undefined {
  return model.efforts.includes(model.defaultEffort) ? model.defaultEffort : model.efforts[0];
}
export interface ModelPreference { modelId: string; efforts: Record<string, Effort> }
export function resolveModelChoice(models: ModelInfo[], defaultModel: string | null | undefined, preference?: ModelPreference) {
  const model = models.find(item => item.id === preference?.modelId) ?? models.find(item => item.id === defaultModel) ?? models[0];
  const saved = model && preference?.efforts[model.id];
  const effort = model ? saved && model.efforts.includes(saved) ? saved : defaultSupportedEffort(model) : undefined;
  return { model, modelId: model?.id ?? '', effort };
}
/** Revalidate against the current connection's catalog at send time. Do not silently change a selected model. */
export function turnModelOptions(models: ModelInfo[], modelId: string, effort?: Effort): { model?: string; effort?: Effort } {
  if (!modelId) return {};
  const model = models.find(item => item.id === modelId);
  if (!model) throw new Error('The selected model is no longer available. Choose a model and try again.');
  if (effort === undefined) return { model: model.id };
  if (!model.efforts.includes(effort)) throw new Error('The selected thinking effort is no longer supported. Choose a supported level and try again.');
  return { model: model.id, effort };
}
const nonnegative = (value: number | undefined | null) => typeof value === 'number' && Number.isFinite(value) ? Math.max(0, value) : 0;
export function contextMetrics(usage?: ThreadUsage) {
  const window = nonnegative(usage?.window) || null;
  const used = nonnegative(usage?.last.total);
  const input = nonnegative(usage?.last.input);
  const cached = Math.min(input, nonnegative(usage?.last.cached));
  return { window, used, free: window === null ? null : Math.max(0, window - used), percent: window === null ? null : Math.min(100, Math.round(used / window * 100)), fresh: input - cached, cached, output: nonnegative(usage?.last.output), reasoning: nonnegative(usage?.last.reasoning) };
}
