import type { Settings } from "./types";

export interface SettingsDraft {
  baseline: Settings;
  draft: Settings;
}

/** Reconcile a new snapshot without replacing fields the user is editing. */
export function syncSettingsDraft(
  latest: Settings,
  current: SettingsDraft,
): SettingsDraft {
  return {
    baseline: latest,
    draft: mergeSettingsDraft(latest, current.baseline, current.draft),
  };
}

/** Preserve settings changed outside this form (for example from the tray). */
export function mergeSettingsDraft(
  latest: Settings,
  baseline: Settings,
  draft: Settings,
): Settings {
  const merged = { ...latest };
  for (const key of Object.keys(draft) as (keyof Settings)[]) {
    if (draft[key] !== baseline[key]) {
      Object.assign(merged, { [key]: draft[key] });
    }
  }
  return merged;
}
