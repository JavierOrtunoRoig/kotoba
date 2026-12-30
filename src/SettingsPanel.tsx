import { useEffect, useRef, useState } from "react";
import { ask, open, save as saveDialog } from "@tauri-apps/plugin-dialog";
import { listen } from "@tauri-apps/api/event";
import {
  disable as disableAutostart,
  enable as enableAutostart,
  isEnabled as isAutostartEnabled,
} from "@tauri-apps/plugin-autostart";
import {
  api,
  type Bootstrap,
  type ImportInspection,
  type ImportMapping,
  type ImportProgress,
  type AnkiConnectSelection,
  type AnkiSourceConflict,
  type AnkiSourceCollision,
  type ReplacementMatch,
  type Settings,
} from "./api";
import { applyAppearance } from "./appearance";
import { LANGUAGES, useT } from "./i18n";
import MappingDialog from "./MappingDialog";
import { restoreBackup as restoreBackupFromFolder } from "./restoreBackup";
import { findUpdate, installUpdate } from "./updates";
import {
  IconArchive,
  IconDownload,
  IconFolder,
  IconImport,
  IconRefresh,
  IconTrash,
  IconUpload,
} from "./Icons";

type Props = {
  boot: Bootstrap;
  onChanged: () => Promise<void> | void;
  onDirtyChange?: (dirty: boolean) => void;
  onToast: (message: string) => void;
};

function Toggle({
  checked,
  onChange,
  label,
  disabled,
}: {
  checked: boolean;
  onChange: (value: boolean) => void;
  label: string;
  disabled?: boolean;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-disabled={disabled || undefined}
      aria-label={label}
      className={`switch ${checked ? "on" : ""}`}
      disabled={disabled}
      onClick={() => onChange(!checked)}
    />
  );
}

export default function SettingsPanel({ boot, onChanged, onToast, onDirtyChange }: Props) {
  const mappingTrigger = useRef<HTMLElement | null>(null);
  const [settings, setSettings] = useState<Settings>(boot.settings);
  const [connection, setConnection] = useState<string | null>(null);
  const [checkingConnection, setCheckingConnection] = useState(false);
  const [ankiProfile, setAnkiProfile] = useState<string | null>(null);
  const [pendingAnkiProfile, setPendingAnkiProfile] = useState<string | null>(null);
  const [ankiDecks, setAnkiDecks] = useState<string[]>([]);
  const [ankiDeck, setAnkiDeck] = useState("");
  const [savedAnki, setSavedAnki] = useState<AnkiConnectSelection | null>(null);
  const [ankiInspection, setAnkiInspection] = useState(false);
  const [reviewingAnkiMappings, setReviewingAnkiMappings] = useState(false);
  const [ankiMessage, setAnkiMessage] = useState("");
  const [syncError, setSyncError] = useState("");
  const [replacement, setReplacement] = useState<{ mapping: ImportMapping; inspection: ImportInspection; matches: ReplacementMatch[] } | null>(null);
  const [replacementSources, setReplacementSources] = useState<Record<number, string>>({});
  const [ankiLastResult, setAnkiLastResult] = useState<Awaited<ReturnType<typeof api.ankiLastResult>>>(null);
  const [ankiConflicts, setAnkiConflicts] = useState<AnkiSourceConflict[]>([]);
  const [ankiCollisions, setAnkiCollisions] = useState<AnkiSourceCollision[]>([]);
  const [collisionChoices, setCollisionChoices] = useState<Record<number, number>>({});
  const [conflictChoices, setConflictChoices] = useState<Record<number, string>>({});
  const [saving, setSaving] = useState(false);
  const [busy, setBusy] = useState(false);
  const [updating, setUpdating] = useState(false);
  const [autostart, setAutostart] = useState(false);
  const [progress, setProgress] = useState<ImportProgress | null>(null);
  const [fileError, setFileError] = useState<string | null>(null);
  const [inspection, setInspection] = useState<ImportInspection | null>(null);
  const [pendingPath, setPendingPath] = useState<string | null>(null);
  const t = useT(settings.language);

  useEffect(() => {
    api.ankiSelection().then(setSavedAnki).catch(() => undefined);
    const refresh = () => { void api.ankiLastResult().then(setAnkiLastResult).catch(() => undefined); void api.ankiConflicts().then(setAnkiConflicts).catch(() => undefined); void api.ankiCollisions().then(setAnkiCollisions).catch(() => undefined); };
    refresh();
    const timer = window.setInterval(refresh, 5000);
    return () => window.clearInterval(timer);
  }, []);

  useEffect(() => { setConnection(null); setSyncError(""); }, [ankiLastResult?.time]);

  async function chooseAnkiProfile() {
    setCheckingConnection(true);
    setAnkiMessage("");
    setConnection(null);
    setPendingAnkiProfile(null);
    setAnkiProfile(null);
    setAnkiDecks([]);
    try {
      const result = await api.checkAnkiConnect();
      if (!result.profile) throw new Error(t("No se puede identificar el perfil activo."));
      if (savedAnki && savedAnki.profile !== result.profile) {
        throw new Error(t("El perfil activo no coincide con el perfil guardado. La importación está bloqueada."));
      }
      setPendingAnkiProfile(result.profile);
    } catch (error) {
      setAnkiProfile(null);
      setAnkiDecks([]);
      setConnection(t("Último intento: conexión no disponible o sincronización pausada."));
      setAnkiMessage(String(error));
    } finally {
      setCheckingConnection(false);
    }
  }

  async function confirmAnkiProfile() {
    if (!pendingAnkiProfile) return;
    setCheckingConnection(true);
    try {
      const decks = await api.ankiDecks(pendingAnkiProfile);
      setAnkiProfile(pendingAnkiProfile);
      setAnkiDecks(decks);
      setAnkiDeck(savedAnki && decks.includes(savedAnki.deck) ? savedAnki.deck : "");
      setConnection(t("Conectado. Perfil activo: {profile}.", { profile: pendingAnkiProfile }));
      setPendingAnkiProfile(null);
    } catch (error) {
      setAnkiMessage(String(error));
    } finally { setCheckingConnection(false); }
  }

  async function inspectAnki() {
    if (!ankiProfile || !ankiDeck) return;
    setBusy(true);
    setAnkiMessage("");
    try {
      const result = await api.inspectAnkiDeck(ankiProfile, ankiDeck);
      if (!result.note_types.length) throw new Error(t("Este mazo y sus submazos no contienen notas."));
      setAnkiInspection(true);
      setInspection(result);
    } catch (error) {
      setAnkiMessage(String(error));
    } finally {
      setBusy(false);
    }
  }

  async function synchronizeAnki() {
    setBusy(true);
    setAnkiMessage("");
    setSyncError("");
    try {
      await api.synchronizeAnki();
      setAnkiConflicts(await api.ankiConflicts());
      setAnkiCollisions(await api.ankiCollisions());
      await onChanged();
    } catch (error) {
      setSyncError(String(error));
    } finally {
      void api.ankiLastResult().then(setAnkiLastResult).catch(() => undefined);
      setBusy(false);
    }
  }

  async function toggleAnkiDeck(deck: string, checked: boolean) {
    if (!savedAnki) return;
    const selected = savedAnki.decks ?? [savedAnki.deck];
    setBusy(true);
    try {
      await api.setAnkiDecks(checked ? [...selected, deck] : selected.filter((name) => name !== deck));
      setSavedAnki(await api.ankiSelection());
      setAnkiLastResult(await api.ankiLastResult());
      await onChanged();
    } catch (error) { setAnkiMessage(String(error)); }
    finally { setBusy(false); }
  }

  useEffect(() => {
    const unlisten = listen<ImportProgress>("import:progress", (event) => {
      setProgress(event.payload);
    });
    return () => {
      void unlisten.then((fn) => fn());
    };
  }, []);

  useEffect(() => {
    // In development the binary is a console app and loads the devUrl: starting with Windows leaves
    // an open window and an error page. Only allowed from the installed app.
    if (boot.dev_build) {
      setAutostart(false);
      setSettings((current) => ({ ...current, launch_at_startup: false }));
      return;
    }
    isAutostartEnabled()
      .then((enabled) => {
        setAutostart(enabled);
        setSettings((current) => ({ ...current, launch_at_startup: enabled }));
      })
      .catch(() => undefined);
  }, [boot.dev_build]);

  // Autostart is applied instantly by the plugin; it does not count as an unsaved change.
  const dirty =
    JSON.stringify({ ...settings, launch_at_startup: false }) !==
    JSON.stringify({ ...boot.settings, launch_at_startup: false });

  useEffect(() => onDirtyChange?.(dirty), [dirty, onDirtyChange]);

  useEffect(() => {
    applyAppearance(settings.theme, settings.font_scale);
  }, [settings.theme, settings.font_scale]);

  function update<K extends keyof Settings>(key: K, value: Settings[K]) {
    setSettings((current) => ({ ...current, [key]: value }));
  }

  function changeMinInterval(value: number) {
    setSettings((current) => ({
      ...current,
      interval_min_minutes: value,
      interval_max_minutes: Math.max(current.interval_max_minutes, value),
    }));
  }

  function changeMaxInterval(value: number) {
    setSettings((current) => ({
      ...current,
      interval_max_minutes: Math.max(value, current.interval_min_minutes),
    }));
  }

  async function save() {
    setSaving(true);
    try {
      const saved = await api.updateSettings(settings);
      setSettings(saved);
      onToast(t("Ajustes guardados"));
      await onChanged();
    } catch (caught) {
      onToast(String(caught));
    } finally {
      setSaving(false);
    }
  }

  async function openLogs() {
    try {
      await api.openLogs();
    } catch (caught) {
      onToast(String(caught));
    }
  }

  async function toggleAutostart(next: boolean) {
    if (boot.dev_build) {
      onToast(t("No disponible en la compilación de desarrollo."));
      return;
    }
    try {
      if (next) {
        await enableAutostart();
      } else {
        await disableAutostart();
      }
      setAutostart(next);
      update("launch_at_startup", next);
    } catch (caught) {
      onToast(String(caught));
    }
  }

  async function checkUpdates() {
    if (boot.dev_build) {
      onToast(t("No disponible en la compilación de desarrollo."));
      return;
    }
    setUpdating(true);
    try {
      const update = await findUpdate();
      if (!update) {
        onToast(t("Ya tienes la última versión."));
        return;
      }
      const accepted = await ask(
        t("kotoba {version} está disponible. ¿Actualizar ahora?", {
          version: update.version,
        }),
        {
          title: t("Actualización disponible"),
          kind: "info",
          okLabel: t("Actualizar ahora"),
          cancelLabel: t("Ahora no"),
        },
      );
      if (!accepted) {
        await update.close();
        return;
      }
      onToast(t("Descargando la actualización…"));
      await installUpdate(update);
    } catch (caught) {
      onToast(String(caught));
    } finally {
      setUpdating(false);
    }
  }

  async function reimport() {
    const selected = await open({
      multiple: false,
      filters: [
        { name: t("Mazo de Anki"), extensions: ["apkg", "txt"] },
        { name: t("Todos"), extensions: ["*"] },
      ],
    });
    if (!selected || Array.isArray(selected)) return;

    setBusy(true);
    setProgress(null);
    try {
      const info = await api.inspectImport(selected);
      setFileError(null);
      setInspection(info);
      setPendingPath(selected);
    } catch (caught) {
      onToast(String(caught));
    } finally {
      setBusy(false);
    }
  }

  async function runMappedImport(mapping: ImportMapping) {
    if (reviewingAnkiMappings && inspection) {
      setBusy(true);
      try {
        await api.reviewAnkiMappings(inspection, mapping);
        setAnkiLastResult(await api.ankiLastResult());
        setAnkiMessage("");
        setInspection(null);
        setReviewingAnkiMappings(false);
        setAnkiInspection(false);
        setAnkiConflicts(await api.ankiConflicts());
        await onChanged();
      } catch (error) { setAnkiMessage(String(error)); void api.ankiLastResult().then(setAnkiLastResult).catch(() => undefined); }
      finally { setBusy(false); }
      return;
    }
    if (ankiInspection && inspection && ankiProfile && ankiDeck) {
      setBusy(true);
      setAnkiMessage("");
      try {
        const matches = await api.previewAnkiReplacement(ankiProfile, ankiDeck, mapping);
        if (matches.length) {
          const defaults: Record<number, string> = {};
          for (const match of matches) {
            if (match.uncertain) defaults[match.note_id] = "__keep__";
          }
          setReplacementSources(defaults);
          setReplacement({ mapping, inspection, matches });
          setInspection(null);
          setAnkiInspection(false);
          return;
        }
        const summary = await api.importAnkiDeck(ankiProfile, ankiDeck, inspection, mapping);
        setSavedAnki(await api.ankiSelection());
        setAnkiLastResult(await api.ankiLastResult());
        const warnings = summary.warnings.flatMap((warning) => {
          if (warning === "Existing or ambiguous words were skipped. Linking them requires the replacement flow.") return [];
          if (warning === "Some audio could not be retrieved; it will be retried during synchronization.") return [];
          const missing = /^(\d+) notes were skipped because they have no reading or meaning\.$/.exec(warning);
          return [missing ? t("Se omitieron {count} notas sin lectura o significado.", { count: missing[1] }) : warning];
        });
        setAnkiMessage([t("Importadas {words} palabras; omitidas {skipped} coincidencias existentes o ambiguas. Para vincularlas será necesario el flujo de reemplazo.", { words: summary.items_inserted, skipped: summary.items_merged }), ...warnings].join(" "));
        setInspection(null);
        setAnkiInspection(false);
        await onChanged();
      } catch (error) {
        setAnkiMessage(String(error));
      } finally { setBusy(false); }
      return;
    }
    if (!pendingPath) return;
    setBusy(true);
    setProgress(null);
    try {
      setFileError(null);
      const summary = await api.importDeck(pendingPath, mapping);
      onToast(
        t("Importadas {words} palabras y {audios} audios", {
          words: summary.items_inserted,
          audios: summary.audio_extracted + summary.audio_reused,
        }),
      );
      setInspection(null);
      setPendingPath(null);
      await onChanged();
    } catch (caught) {
      setFileError(String(caught));
    } finally {
      setBusy(false);
      setProgress(null);
    }
  }

  async function confirmReplacement() {
    if (!replacement || !ankiProfile || !ankiDeck) return;
    const choices = replacement.matches.map((match) => {
      const source = replacementSources[match.note_id];
      if (source === "__keep__") return { note_id: match.note_id, item_id: match.candidates[0].item_id, source_uid: "" };
      if (!source) return null;
      const [item_id, source_uid] = JSON.parse(source) as [number, string];
      return { note_id: match.note_id, item_id, source_uid };
    });
    if (choices.some((choice) => !choice)) return;
    setBusy(true);
    try {
      const summary = await api.replaceAnkiImport(ankiProfile, ankiDeck, replacement.inspection, replacement.mapping, replacement.matches, choices.filter((choice) => choice !== null));
      setSavedAnki(await api.ankiSelection());
      setAnkiLastResult(await api.ankiLastResult());
      setReplacement(null);
      setAnkiMessage(t("Mazo vinculado. Se omitieron {count} coincidencias existentes; las palabras conservadas no se vincularon automáticamente.", { count: summary.items_merged }));
      await onChanged();
    } catch (error) { setAnkiMessage(String(error)); }
    finally { setBusy(false); }
  }

  async function exportBackup() {
    const selected = await open({ directory: true, multiple: false });
    if (!selected || Array.isArray(selected)) return;

    setBusy(true);
    try {
      const folder = await api.exportBackup(selected);
      onToast(t("Copia guardada en {folder}", { folder }));
    } catch (caught) {
      onToast(String(caught));
    } finally {
      setBusy(false);
    }
  }

  async function restoreBackup() {
    setBusy(true);
    try {
      const restored = await restoreBackupFromFolder(t);
      if (!restored) return;
      setSettings(restored);
      onToast(t("Copia restaurada"));
      await onChanged();
    } catch (caught) {
      onToast(String(caught));
    } finally {
      setBusy(false);
    }
  }

  async function exportHistory() {
    const selected = await saveDialog({
      defaultPath: "kotoba-history.csv",
      filters: [{ name: "CSV", extensions: ["csv"] }],
    });
    if (!selected) return;

    setBusy(true);
    try {
      const path = await api.exportHistory(selected);
      onToast(t("Historial guardado en {path}", { path }));
    } catch (caught) {
      onToast(String(caught));
    } finally {
      setBusy(false);
    }
  }

  async function resetProgress() {
    if (
      !window.confirm(
        t(
          "¿Reiniciar el repaso? Se borra el historial y los intervalos, pero se conservan las palabras.",
        ),
      )
    ) {
      return;
    }
    setBusy(true);
    try {
      await api.resetProgress();
      onToast(t("Progreso reiniciado"));
      await onChanged();
    } catch (caught) {
      onToast(String(caught));
    } finally {
      setBusy(false);
    }
  }

  async function clearLibrary() {
    if (
      !window.confirm(
        t(
          "¿Borrar todas las palabras importadas? Tendrás que volver a importar el mazo.",
        ),
      )
    ) {
      return;
    }
    setBusy(true);
    try {
      await api.clearLibrary();
      onToast(t("Biblioteca borrada"));
      await onChanged();
    } catch (caught) {
      onToast(String(caught));
    } finally {
      setBusy(false);
    }
  }

  const themeDescription =
    settings.theme === "auto"
      ? t("Sigue el tema de Windows.")
      : settings.theme === "light"
        ? t("Tema claro, papel y tinta.")
        : t("Tema oscuro, lectura nocturna.");

  const pendingSummary = ankiLastResult?.summary;
  const otherPending = pendingSummary && pendingSummary.pending - (pendingSummary.audio_pending ?? 0)
    - (pendingSummary.conflicts_pending ?? 0) - (pendingSummary.collisions_pending ?? 0);

  return (
    <section className="settings">
      <header className="view-head">
        <div>
          <span className="eyebrow">{t("Ajustes")}</span>
          <h1>{t("Tu ritmo")}</h1>
          <p className="sub">
            {t(
              "Un equilibrio entre no olvidar y no molestar. Los cambios se aplican al guardar.",
            )}
          </p>
        </div>
      </header>

      <article className="panel">
        <div className="panel-head"><div>
          <h2>AnkiConnect</h2>
          <p className="muted">{t("Inicia Anki con el complemento AnkiConnect instalado para comprobar la conexión.")}</p>
        </div></div>
        <div className="field">
          <div><div className="field-label">{t("Activar AnkiConnect")}</div>
            <div className="field-desc">{t("La importación es manual y mantiene el progreso de Anki independiente.")}</div></div>
          <Toggle checked={settings.ankiconnect_enabled} onChange={(value) => { update("ankiconnect_enabled", value); setReplacement(null); setConnection(null); setAnkiProfile(null); setPendingAnkiProfile(null); setAnkiDecks([]); }} label={t("Activar AnkiConnect")} />
        </div>
        <div className="field">
          <div role="status">{connection ?? (boot.settings.ankiconnect_enabled && ankiLastResult
            ? (ankiLastResult.error ? t("Último intento: conexión no disponible o sincronización pausada.") : ankiLastResult.successful_sync ? t("Último intento: conectado.") : t("Estado de conexión desconocido."))
            : t("Estado de conexión desconocido."))}</div>
          <button type="button" disabled={!settings.ankiconnect_enabled || !boot.settings.ankiconnect_enabled || checkingConnection || !!replacement} onClick={() => void chooseAnkiProfile()}>{t("Comprobar conexión")}</button>
        </div>
        {settings.ankiconnect_enabled && !boot.settings.ankiconnect_enabled && <p className="muted small">{t("Guarda los ajustes para conectar.")}</p>}
        {pendingAnkiProfile && <div role="group" aria-label={t("Confirmar perfil de Anki")}>
          <p>{t("¿Confirmas el perfil de Anki «{profile}»? Si sustituyes su colección por otra con el mismo nombre, kotoba no podrá detectarlo.", { profile: pendingAnkiProfile })}</p>
          <button type="button" disabled={checkingConnection} onClick={() => void confirmAnkiProfile()}>{t("Confirmar")}</button>{" "}
          <button type="button" disabled={checkingConnection} onClick={() => setPendingAnkiProfile(null)}>{t("Cancelar")}</button>
        </div>}
        {savedAnki && <p className="muted small">{t("Mazo guardado: {deck} · Perfil: {profile}", { deck: savedAnki.deck, profile: savedAnki.profile })}</p>}
        {savedAnki && (savedAnki.known_decks ?? savedAnki.decks ?? [savedAnki.deck]).map((deck) => <label key={deck} className="field">
          <input type="checkbox" checked={(savedAnki.decks ?? [savedAnki.deck]).includes(deck)} disabled={busy || !boot.settings.ankiconnect_enabled} onChange={(event) => void toggleAnkiDeck(deck, event.currentTarget.checked)} /> {deck}
        </label>)}
        {savedAnki && <div role="status" className="muted small">
          <p>{ankiLastResult?.last_success
            ? t("Última sincronización correcta: {time}", { time: new Date(ankiLastResult.last_success).toLocaleString(settings.language) })
            : t("No consta ninguna sincronización correcta para esta selección.")}</p>
          {ankiLastResult?.kind !== "import" && ankiLastResult?.time && <p>
            {t("Último intento: {time}", { time: new Date(ankiLastResult.time).toLocaleString(settings.language) })}: {ankiLastResult.error
              ? ankiLastResult.error.startsWith("The active Anki profile changed")
                ? t("El perfil activo de Anki ha cambiado. Abre el perfil guardado y comprueba la conexión.")
                : ankiLastResult.error.startsWith("Cannot reach AnkiConnect") || ankiLastResult.error.includes("AnkiConnect HTTP error")
                  ? t("No se pudo conectar. Comprueba que Anki y AnkiConnect estén abiertos y vuelve a intentarlo.")
                  : <>{ankiLastResult.error} {t("Comprueba la conexión y vuelve a intentarlo.")}</>
              : ankiLastResult.successful_sync ? t("Sincronización correcta.") : t("Resultado histórico disponible; no se conoce su tipo.")}
          </p>}
          {ankiLastResult?.successful_sync && !ankiLastResult.error && !ankiLastResult.summary_from_import && ankiLastResult.summary && <p>{t("Sincronización: {added} añadidas, {updated} actualizadas, {retired} retiradas, {pending} pendientes.", ankiLastResult.summary)}</p>}
          {!!ankiLastResult?.summary?.audio_pending && <p>{t("No se pudo recuperar el audio de {count} notas; se volverá a intentar en la próxima sincronización.", { count: ankiLastResult.summary.audio_pending })} {t("Usa Sincronizar ahora para reintentar.")}</p>}
          {ankiLastResult?.unverified_audio_pending && <p>{t("Había audio pendiente en una comprobación anterior. Sincroniza ahora para comprobar esta selección.")}</p>}
          {ankiLastResult?.unverified_pending && <p>{t("Había notas pendientes en una comprobación anterior. Sincroniza ahora para comprobar esta selección.")}</p>}
          {!!ankiLastResult?.summary?.audio_conflicts && <p>{t("Hay {count} palabras con audio distinto entre fuentes activas.", { count: ankiLastResult.summary.audio_conflicts })} {t("Elige una fuente en Conflictos de fuentes.")}</p>}
          {!!otherPending && otherPending > 0 && <p>{t("Hay notas pendientes. Revisa los mapeos y los conflictos antes de sincronizar de nuevo.")}</p>}
        </div>}
        {savedAnki && <button type="button" disabled={!settings.ankiconnect_enabled || !boot.settings.ankiconnect_enabled || busy} onClick={() => void synchronizeAnki()}>{t("Sincronizar ahora")}</button>}
        {savedAnki && <button type="button" disabled={!settings.ankiconnect_enabled || !boot.settings.ankiconnect_enabled || busy} onClick={(event) => {
          mappingTrigger.current = event.currentTarget;
          setBusy(true);
          setAnkiMessage("");
          void api.inspectAnkiMappings().then((result) => { setReviewingAnkiMappings(true); setAnkiInspection(true); setInspection(result); }).catch((error) => setAnkiMessage(String(error))).finally(() => setBusy(false));
        }}>{t("Revisar mapeos")}</button>}
        {ankiConflicts.length > 0 && <div role="group" aria-label={t("Conflictos de fuentes")}>
          <h3>{t("Conflictos de fuentes")}</h3>
          <p>{t("Elige qué fuente usar para cada palabra. Se conservará tu elección en las próximas sincronizaciones.")}</p>
          {ankiConflicts.map((conflict) => <fieldset key={conflict.item_id} disabled={busy || !boot.settings.ankiconnect_enabled}>
            <legend>{t("Palabra: {reading}", { reading: conflict.sources[0]?.content.reading ?? "" })}</legend>
            {conflict.sources.map((source) => <label className="field" key={source.source_uid}>
              <input type="radio" name={`anki-conflict-${conflict.item_id}`} value={source.source_uid} checked={conflictChoices[conflict.item_id] === source.source_uid} onChange={() => setConflictChoices((previous) => ({ ...previous, [conflict.item_id]: source.source_uid }))} />
              <span><strong>{source.content.reading} — {source.content.meaning}</strong><br />{[source.content.kanji, source.content.gloss, source.content.lesson, source.content.category, source.content.tags].filter(Boolean).join(" · ")}<br /><small>{source.source_uid} · {t("Audio: {audio}", { audio: source.content.audio_file?.slice(0, 8) ?? t("Sin audio") })}</small></span>
            </label>)}
            <button type="button" disabled={!conflictChoices[conflict.item_id]} onClick={() => {
              setBusy(true);
              void api.resolveAnkiConflict(conflict, conflictChoices[conflict.item_id]).then(async () => {
                setAnkiConflicts(await api.ankiConflicts());
                setAnkiCollisions(await api.ankiCollisions());
                setAnkiLastResult(await api.ankiLastResult());
                setConflictChoices((previous) => { const next = { ...previous }; delete next[conflict.item_id]; return next; });
                await onChanged();
              }).catch((error) => { setAnkiMessage(String(error)); void api.ankiConflicts().then(setAnkiConflicts); }).finally(() => setBusy(false));
            }}>{t("Usar fuente seleccionada")}</button>
          </fieldset>)}
        </div>}
        {ankiCollisions.length > 0 && <div role="group" aria-label={t("Palabras coincidentes")}>
          <h3>{t("Palabras coincidentes")}</h3>
          <p>{t("Elige qué progreso conservar para la palabra unificada. El otro quedará archivado sin borrarse.")}</p>
          {ankiCollisions.map((collision) => <fieldset key={collision.item_id} disabled={busy || !boot.settings.ankiconnect_enabled}>
            <legend>{t("Nuevo contenido de {source}: {reading} — {meaning}", { source: collision.incoming.source_uid, reading: collision.incoming.content.reading, meaning: collision.incoming.content.meaning })}</legend>
            {[
              { id: collision.item_id, content: collision.current, progress: collision.current_progress },
              { id: collision.other_item_id, content: collision.other, progress: collision.other_progress },
            ].map(({ id, content, progress }) => <label className="field" key={id}>
              <input type="radio" name={`anki-collision-${collision.item_id}`} checked={collisionChoices[collision.item_id] === id} onChange={() => setCollisionChoices((previous) => ({ ...previous, [collision.item_id]: id }))} />
              <span><strong>{content.reading} — {content.meaning}</strong><br />{t("Repasos: {reviews} · aciertos programados: {reps} · fallos: {lapses} · intervalo: {interval} min", { ...progress, interval: progress.interval_minutes })}<br />{t("Facilidad: {ease} · vencimiento: {due}", { ease: progress.ease, due: progress.due_at ? new Date(progress.due_at * 1000).toLocaleString(settings.language) : "—" })}</span>
            </label>)}
            <button type="button" disabled={!collisionChoices[collision.item_id]} onClick={() => {
              setBusy(true);
              void api.resolveAnkiCollision(collision, collisionChoices[collision.item_id]).then(async () => {
                setAnkiCollisions(await api.ankiCollisions());
                setAnkiConflicts(await api.ankiConflicts());
                setAnkiLastResult(await api.ankiLastResult());
                setCollisionChoices((previous) => { const next = { ...previous }; delete next[collision.item_id]; return next; });
                await onChanged();
              }).catch((error) => { setAnkiMessage(String(error)); void api.ankiCollisions().then(setAnkiCollisions); }).finally(() => setBusy(false));
            }}>{t("Unificar con el progreso seleccionado")}</button>
          </fieldset>)}
        </div>}
        {ankiProfile && <div className="field">
          <label htmlFor="anki-deck">{t("Mazo y submazos")}</label>
          <select id="anki-deck" disabled={!!replacement} value={ankiDeck} onChange={(event) => setAnkiDeck(event.currentTarget.value)}>
            <option value="">{t("Selecciona un mazo")}</option>
            {ankiDecks.map((deck) => <option key={deck} value={deck}>{deck}</option>)}
          </select>
          <button type="button" disabled={!ankiDeck || busy || !!replacement} onClick={(event) => { mappingTrigger.current = event.currentTarget; void inspectAnki(); }}>{t("Revisar mapeo e importar")}</button>
        </div>}
        {replacement && <div role="group" aria-label={t("Revisar reemplazo del mazo")}>
          <h3>{t("Revisar reemplazo del mazo")}</h3>
          <p>{t("Selecciona la fuente importada para cada palabra. El progreso se reiniciará salvo que otra fuente siga activa. Cancelar no cambia nada.")}</p>
          {[false, true].map((uncertain) => replacement.matches.some((match) => match.uncertain === uncertain) && <details key={String(uncertain)} open={!uncertain}>
            <summary>{uncertain ? t("Otras fuentes importadas sin identificar") : t("Posibles coincidencias y palabras ausentes")}</summary>
          {replacement.matches.filter((match) => match.uncertain === uncertain).map((match) => {
            const source = replacementSources[match.note_id] ?? "";
            const selected = source && source !== "__keep__" ? JSON.parse(source) as [number, string] : null;
            const candidate = match.candidates.find((item) => item.item_id === selected?.[0] && item.sources.includes(selected[1]));
            return <div className="field" key={match.note_id}>
              <div><strong>{match.reading}</strong> — {match.meaning} {match.missing && <span>{match.uncertain ? t("Origen no identificado; se conservará salvo que lo selecciones.") : t("No está en el mazo conectado.")}</span>}
                {!match.missing && <details><summary>{t("Campos de Anki")}</summary>{match.connected_fields.map(([name, value]) => <div key={name}><strong>{name}:</strong> {value}</div>)}</details>}
                {candidate && <div className="muted small">{t("Importada: {reading} — {meaning}", { reading: candidate.reading, meaning: candidate.meaning })}<br />{[candidate.kanji, candidate.kanji_gloss, candidate.lesson, candidate.category, candidate.tags, candidate.audio_file].filter(Boolean).join(" · ")}<br />
                  {t("Repasos: {reviews} · aciertos programados: {reps} · fallos: {lapses} · intervalo: {interval} min", { reviews: candidate.reviews, reps: candidate.reps, lapses: candidate.lapses, interval: candidate.interval_minutes })}<br />
                  {t("Facilidad: {ease} · vencimiento: {due}", { ease: candidate.ease, due: candidate.due_at ? new Date(candidate.due_at * 1000).toLocaleString(settings.language) : "—" })}<br />
                  {candidate.active_sources.some((active) => active !== selected?.[1]) ? t("Otra fuente activa conserva el progreso.") : t("Este progreso se reiniciará.")}</div>}
              </div>
              <select aria-label={t("Fuente importada de {word}", { word: match.reading })} value={source} onChange={(event) => { const value = event.currentTarget.value; setReplacementSources((current) => ({ ...current, [match.note_id]: value })); }}>
                <option value="">{t("Selecciona una fuente")}</option>
                <option value="__keep__">{t("Conservar la palabra importada")}</option>
                {match.candidates.flatMap((item) => item.sources.map((uid) => <option key={`${item.item_id}:${uid}`} value={JSON.stringify([item.item_id, uid])}>{match.missing ? `${t("Retirar fuente")}: ` : ""}{item.reading} — {item.meaning} · {uid.split("\u001f").join("::")}</option>))}
              </select>
            </div>;
          })}
          </details>)}
          <button type="button" disabled={busy || replacement.matches.some((match) => !replacementSources[match.note_id])} onClick={() => void confirmReplacement()}>{t("Confirmar reemplazo")}</button>{" "}
          <button type="button" disabled={busy} onClick={() => setReplacement(null)}>{t("Cancelar")}</button>
        </div>}
        {ankiMessage && <p role="status" className="muted small">{ankiMessage}</p>}
        {syncError && <p role="status" className="muted small">{syncError}</p>}
      </article>
      <article className="panel">
        <div className="panel-head">
          <div>
            <h2>{t("Apariencia")}</h2>
            <p className="muted">{t("Tema, idioma y tamaño de la interfaz.")}</p>
          </div>
        </div>

        <div className="field">
          <div>
            <div className="field-label">{t("Tema")}</div>
            <div className="field-desc">{themeDescription}</div>
          </div>
          <div className="segmented" role="group" aria-label={t("Tema")}>
            {(
              [
                ["auto", t("Auto")],
                ["light", t("Claro")],
                ["dark", t("Oscuro")],
              ] as const
            ).map(([value, label]) => (
              <button
                key={value}
                type="button"
                className={settings.theme === value ? "active" : ""}
                aria-pressed={settings.theme === value}
                onClick={() => update("theme", value)}
              >
                {label}
              </button>
            ))}
          </div>
        </div>

        <div className="field">
          <div>
            <div className="field-label">{t("Idioma")}</div>
            <div className="field-desc">
              {t("Cambia los textos de la interfaz y de la bandeja.")}
            </div>
          </div>
          <div className="segmented" role="group" aria-label={t("Idioma")}>
            {LANGUAGES.map((language) => (
              <button
                key={language.id}
                type="button"
                lang={language.id}
                className={settings.language === language.id ? "active" : ""}
                aria-pressed={settings.language === language.id}
                onClick={() => update("language", language.id)}
              >
                {language.label}
              </button>
            ))}
          </div>
        </div>

        <div className="field">
          <div>
            <div className="field-label">{t("Tamaño de la interfaz")}</div>
            <div className="field-desc">
              {t("Escala el texto y los controles de la interfaz.")}
            </div>
          </div>
          <div className="range-control single">
            <input
              type="range"
              min={90}
              max={125}
              step={5}
              value={settings.font_scale}
              aria-label={t("Tamaño de la interfaz")}
              onChange={(event) =>
                update("font_scale", Number(event.currentTarget.value))
              }
            />
            <output>{settings.font_scale}%</output>
          </div>
        </div>
      </article>

      <article className="panel">
        <div className="panel-head">
          <div>
            <h2>{t("Frecuencia")}</h2>
            <p className="muted">{t("Cuándo y cuánto aparece el repaso.")}</p>
          </div>
        </div>

        <div className="field">
          <div>
            <div className="field-label">{t("Intervalo entre retos")}</div>
            <div className="field-desc">
              {t("Cada cuánto puede aparecer un micro-reto.")}
            </div>
          </div>
          <div className="range-pair">
            <label className="range-control">
              <span>{t("mín")}</span>
              <input
                type="range"
                min={1}
                max={120}
                value={settings.interval_min_minutes}
                onChange={(event) =>
                  changeMinInterval(Number(event.currentTarget.value))
                }
              />
              <output>
                {t("{n} min", { n: settings.interval_min_minutes })}
              </output>
            </label>
            <label className="range-control">
              <span>{t("máx")}</span>
              <input
                type="range"
                min={1}
                max={180}
                value={settings.interval_max_minutes}
                onChange={(event) =>
                  changeMaxInterval(Number(event.currentTarget.value))
                }
              />
              <output>
                {t("{n} min", { n: settings.interval_max_minutes })}
              </output>
            </label>
          </div>
        </div>

        <div className="field">
          <div>
            <div className="field-label">{t("Máximo por día")}</div>
            <div className="field-desc">
              {settings.max_per_day === 0
                ? t("Sin límite diario.")
                : t("Hasta {n} repasos al día.", { n: settings.max_per_day })}
            </div>
          </div>
          <div className="range-control single">
            <input
              type="range"
              min={0}
              max={200}
              step={5}
              value={settings.max_per_day}
              aria-label={t("Máximo por día")}
              onChange={(event) =>
                update("max_per_day", Number(event.currentTarget.value))
              }
            />
            <output>
              {settings.max_per_day === 0 ? "∞" : settings.max_per_day}
            </output>
          </div>
        </div>

        <div className="field">
          <div>
            <div className="field-label">{t("Pausar repasos")}</div>
            <div className="field-desc">
              {t("La app sigue en la bandeja, pero no interrumpe.")}
            </div>
          </div>
          <Toggle
            checked={settings.paused}
            onChange={(value) => update("paused", value)}
            label={t("Pausar repasos")}
          />
        </div>
      </article>

      <article className="panel">
        <div className="panel-head">
          <div>
            <h2>{t("No molestar")}</h2>
            <p className="muted">{t("Horas en las que kotoba se queda callado.")}</p>
          </div>
        </div>

        <div className="field">
          <div>
            <div className="field-label">{t("Activar horario de silencio")}</div>
            <div className="field-desc">
              {t("Útil para la noche o para reuniones.")}
            </div>
          </div>
          <Toggle
            checked={settings.dnd_enabled}
            onChange={(value) => update("dnd_enabled", value)}
            label={t("Activar horario de silencio")}
          />
        </div>

        <div className={`field ${!settings.dnd_enabled ? "disabled" : ""}`}>
          <div>
            <div className="field-label">{t("Desde / hasta")}</div>
            <div className="field-desc">
              {t("Si la hora final es menor, el rango cruza la medianoche.")}
            </div>
          </div>
          <div className="time-pair">
            <input
              type="time"
              value={settings.dnd_start}
              disabled={!settings.dnd_enabled}
              aria-label={t("Desde")}
              onChange={(event) => update("dnd_start", event.currentTarget.value)}
            />
            <span>→</span>
            <input
              type="time"
              value={settings.dnd_end}
              disabled={!settings.dnd_enabled}
              aria-label={t("Hasta")}
              onChange={(event) => update("dnd_end", event.currentTarget.value)}
            />
          </div>
        </div>
      </article>

      <article className="panel">
        <div className="panel-head">
          <div>
            <h2>{t("Progreso")}</h2>
            <p className="muted">{t("Nivel, racha, logros y objetivos.")}</p>
          </div>
        </div>

        <div className="field">
          <div>
            <div className="field-label">{t("Objetivo semanal")}</div>
            <div className="field-desc">
              {t("Repasos por semana. 0 = sin objetivo.")}
            </div>
          </div>
          <div className="range-control single">
            <input
              type="range"
              min={0}
              max={100}
              step={5}
              value={settings.weekly_goal}
              aria-label={t("Objetivo semanal")}
              onChange={(event) =>
                update("weekly_goal", Number(event.currentTarget.value))
              }
            />
            <output>
              {settings.weekly_goal === 0 ? "∞" : settings.weekly_goal}
            </output>
          </div>
        </div>

        <div className="field">
          <div>
            <div className="field-label">{t("Dominio por lección")}</div>
            <div className="field-desc">
              {t(
                "Porcentaje de palabras maduras necesario para dominar una lección, sin palabras nuevas.",
              )}
            </div>
          </div>
          <div className="range-control single">
            <input
              type="range"
              min={50}
              max={100}
              step={5}
              value={settings.lesson_mastery_percent}
              aria-label={t("Dominio por lección")}
              onChange={(event) =>
                update(
                  "lesson_mastery_percent",
                  Number(event.currentTarget.value),
                )
              }
            />
            <output>{settings.lesson_mastery_percent}%</output>
          </div>
        </div>

        <div className="field">
          <div>
            <div className="field-label">{t("Reparar racha")}</div>
            <div className="field-desc">
              {t(
                "Si fallas un día, gastar un salvavidas para mantener la racha. Los salvavidas se ganan al cumplir el objetivo semanal.",
              )}
            </div>
          </div>
          <Toggle
            checked={settings.streak_repair}
            onChange={(value) => update("streak_repair", value)}
            label={t("Reparar racha")}
          />
        </div>

        <div className="field">
          <div>
            <div className="field-label">{t("Notificaciones de hitos")}</div>
            <div className="field-desc">
              {t(
                "Avisar al completar el objetivo semanal o desbloquear un logro. Respeta el modo no molestar y la pantalla completa.",
              )}
            </div>
          </div>
          <Toggle
            checked={settings.milestone_notifications}
            onChange={(value) => update("milestone_notifications", value)}
            label={t("Notificaciones de hitos")}
          />
        </div>
      </article>

      <article className="panel">
        <div className="panel-head">
          <div>
            <h2>{t("Aparición")}</h2>
            <p className="muted">{t("Cómo y dónde aparece el micro-reto.")}</p>
          </div>
        </div>

        <div className="field">
          <div>
            <div className="field-label">{t("Modo")}</div>
            <div className="field-desc">
              {t(
                "Popup: tarjeta flotante. Widget: ventana siempre visible. Toast: notificación nativa de Windows.",
              )}
            </div>
          </div>
          <div
            className="segmented"
            role="group"
            aria-label={t("Modo de aparición")}
          >
            {(["popup", "widget", "toast"] as const).map((mode) => (
              <button
                key={mode}
                type="button"
                className={settings.mode === mode ? "active" : ""}
                aria-pressed={settings.mode === mode}
                onClick={() => update("mode", mode)}
              >
                {mode === "popup" ? "Popup" : mode === "widget" ? "Widget" : "Toast"}
              </button>
            ))}
          </div>
        </div>

        <div className="field">
          <div>
            <div className="field-label">{t("Silenciar en pantalla completa")}</div>
            <div className="field-desc">
              {t(
                "No interrumpir juegos, vídeos, presentaciones ni el modo silencio de Windows.",
              )}
            </div>
          </div>
          <Toggle
            checked={settings.suppress_fullscreen}
            onChange={(value) => update("suppress_fullscreen", value)}
            label={t("Silenciar en pantalla completa")}
          />
        </div>

        {settings.mode === "toast" && (
          <p className="small muted">
            {t(
              "El toast es una notificación nativa: toca la notificación o el icono de la bandeja para abrir el reto.",
            )}
          </p>
        )}
        {settings.mode === "widget" && (
          <p className="small muted">
            {t(
              "El widget aparece en la esquina inferior derecha. Puedes arrastrarlo y ocultarlo cuando quieras.",
            )}
          </p>
        )}
      </article>

      <article className="panel">
        <div className="panel-head">
          <div>
            <h2>{t("Contenido")}</h2>
            <p className="muted">{t("Qué se pregunta y cómo.")}</p>
          </div>
        </div>

        <div className="field">
          <div>
            <div className="field-label">{t("Dirección del ejercicio")}</div>
            <div className="field-desc">
              {t(
                "JP → ES para reconocer; ES → JP para producir. Alternar mezcla ambas.",
              )}
            </div>
          </div>
          <div className="segmented" role="group" aria-label={t("Dirección")}>
            {(["random", "alternate"] as const).map((mode) => (
              <button
                key={mode}
                type="button"
                className={settings.direction_mode === mode ? "active" : ""}
                aria-pressed={settings.direction_mode === mode}
                onClick={() => update("direction_mode", mode)}
              >
                {mode === "random" ? t("Aleatoria") : t("Alternar")}
              </button>
            ))}
          </div>
        </div>

        <div className="field">
          <div>
            <div className="field-label">{t("Incluir plantillas y gramática")}</div>
            <div className="field-desc">
              {t(
                "Notas con 〜, «+ negative» o «...». Recomendado dejarlas fuera al principio.",
              )}
            </div>
          </div>
          <Toggle
            checked={settings.include_patterns}
            onChange={(value) => update("include_patterns", value)}
            label={t("Incluir plantillas")}
          />
        </div>

        <div className="field">
          <div>
            <div className="field-label">{t("Audio automático en JP → ES")}</div>
            <div className="field-desc">
              {t("En ES → JP el audio suena solo después de responder.")}
            </div>
          </div>
          <Toggle
            checked={settings.audio_autoplay}
            onChange={(value) => update("audio_autoplay", value)}
            label={t("Audio automático")}
          />
        </div>

        <div className="field">
          <div>
            <div className="field-label">{t("Nuevas por día")}</div>
            <div className="field-desc">
              {t(
                "Palabras nuevas que se introducen cada día, en orden de lección y subapartado. 0 = ninguna.",
              )}
            </div>
          </div>
          <div className="range-control single">
            <input
              type="range"
              min={0}
              max={50}
              step={1}
              value={settings.new_per_day}
              aria-label={t("Nuevas por día")}
              onChange={(event) =>
                update("new_per_day", Number(event.currentTarget.value))
              }
            />
            <output>{settings.new_per_day}</output>
          </div>
        </div>

        <div className="field">
          <div>
            <div className="field-label">{t("Mezcla de nuevas")}</div>
            <div className="field-desc">
              {t(
                "0 = primero los repasos vencidos. Con repasos pendientes, este porcentaje decide cuántas nuevas se muestran.",
              )}
            </div>
          </div>
          <div className="range-control single">
            <input
              type="range"
              min={0}
              max={100}
              step={10}
              value={settings.new_mix_percent}
              aria-label={t("Mezcla de nuevas")}
              onChange={(event) =>
                update(
                  "new_mix_percent",
                  Number(event.currentTarget.value),
                )
              }
            />
            <output>{settings.new_mix_percent}%</output>
          </div>
        </div>
      </article>

      <article className="panel">
        <div className="panel-head">
          <div>
            <h2>{t("Sistema")}</h2>
            <p className="muted">{t("Integración con Windows.")}</p>
          </div>
        </div>

        <div className="field">
          <div>
            <div className="field-label">{t("Arrancar con Windows")}</div>
            <div className="field-desc">
              {boot.dev_build
                ? t("No disponible en la compilación de desarrollo.")
                : t("kotoba se inicia en la bandeja sin abrir ninguna ventana.")}
            </div>
          </div>
          <Toggle
            checked={autostart}
            onChange={(value) => void toggleAutostart(value)}
            label={t("Arrancar con Windows")}
            disabled={boot.dev_build}
          />
        </div>

        <div className="field">
          <div>
            <div className="field-label">{t("Actualizaciones")}</div>
            <div className="field-desc">
              {boot.dev_build
                ? t("No disponible en la compilación de desarrollo.")
                : t("Comprueba si hay una versión nueva de kotoba.")}
            </div>
          </div>
          <button
            type="button"
            className="ghost"
            disabled={updating || boot.dev_build}
            onClick={() => void checkUpdates()}
          >
            <IconRefresh size={16} />
            {updating ? t("Comprobando…") : t("Buscar actualizaciones")}
          </button>
        </div>

        <div className="field">
          <div>
            <div className="field-label">{t("Registro de la app")}</div>
            <div className="field-desc">
              {t("Abre la carpeta con los logs para diagnosticar problemas.")}
            </div>
          </div>
          <button
            type="button"
            className="ghost"
            onClick={() => void openLogs()}
          >
            <IconFolder size={16} />
            {t("Abrir carpeta")}
          </button>
        </div>
      </article>

      <article className="panel">
        <div className="panel-head">
          <div>
            <h2>{t("Datos")}</h2>
            <p className="muted">
              {t(
                "Todo es local. Puedes reimportar el mazo sin perder el progreso de las palabras que ya existen.",
              )}
            </p>
          </div>
        </div>

        <div className="data-actions">
          <button
            type="button"
            className="ghost"
            onClick={(event) => { mappingTrigger.current = event.currentTarget; void reimport(); }}
            disabled={busy}
          >
            <IconImport size={16} />
            {t("Reimportar mazo")}
          </button>
          <button
            type="button"
            className="ghost"
            onClick={() => void exportBackup()}
            disabled={busy}
          >
            <IconArchive size={16} />
            {t("Exportar copia")}
          </button>
          <button
            type="button"
            className="ghost"
            onClick={() => void restoreBackup()}
            disabled={busy}
          >
            <IconUpload size={16} />
            {t("Restaurar copia")}
          </button>
          <button
            type="button"
            className="ghost"
            onClick={() => void exportHistory()}
            disabled={busy}
          >
            <IconDownload size={16} />
            {t("Exportar historial")}
          </button>
          <button
            type="button"
            className="ghost"
            onClick={() => void resetProgress()}
            disabled={busy}
          >
            <IconRefresh size={16} />
            {t("Reiniciar progreso")}
          </button>
          <button
            type="button"
            className="ghost danger"
            onClick={() => void clearLibrary()}
            disabled={busy}
          >
            <IconTrash size={16} />
            {t("Borrar biblioteca")}
          </button>
        </div>

        {busy && progress && (
          <div className="inline-progress">
            <div className="progress-track">
              <div
                className="progress-fill"
                style={{
                  width: `${
                    progress.total > 0
                      ? Math.min(100, (progress.current / progress.total) * 100)
                      : 0
                  }%`,
                }}
              />
            </div>
            <span className="small muted">
              {progress.current} / {progress.total}
            </span>
          </div>
        )}
      </article>

      <div className="settings-actions">
        <span className="muted">
          {dirty ? t("Hay cambios sin guardar.") : t("Todo guardado.")}
        </span>
        <div className="settings-buttons">
          <button
            type="button"
            className="ghost"
            onClick={() => setSettings(boot.settings)}
            disabled={!dirty || saving}
          >
            {t("Descartar")}
          </button>
          <button
            type="button"
            className="primary"
            onClick={() => void save()}
            disabled={!dirty || saving}
          >
            {saving ? t("Guardando…") : t("Guardar cambios")}
          </button>
        </div>
      </div>

      {inspection && (
        <MappingDialog
          returnFocus={mappingTrigger.current}
          inspection={inspection}
          language={settings.language}
          busy={busy}
          reviewing={reviewingAnkiMappings}
          error={ankiInspection ? ankiMessage : fileError}
          onCancel={() => {
            setInspection(null);
            setPendingPath(null);
            setAnkiInspection(false);
            setReviewingAnkiMappings(false);
          }}
          onImport={runMappedImport}
        />
      )}
    </section>
  );
}
