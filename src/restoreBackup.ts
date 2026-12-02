import { open } from "@tauri-apps/plugin-dialog";
import { api, type Settings } from "./api";
import type { TFunc } from "./i18n";

/** Returns null when the user cancels the folder picker or confirmation. */
export async function restoreBackup(t: TFunc): Promise<Settings | null> {
  const selected = import.meta.env.VITE_KOTOBA_E2E === "1"
    ? (window as Window & { __KOTOBA_E2E_BACKUP?: string }).__KOTOBA_E2E_BACKUP
    : await open({ directory: true, multiple: false });
  if (!selected || Array.isArray(selected)) return null;
  if (!window.confirm(t("Se reemplazarán las palabras, el audio y el progreso actuales. ¿Continuar?"))) {
    return null;
  }
  return api.restoreBackup(selected);
}
