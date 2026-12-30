import { useCallback, useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { ask } from "@tauri-apps/plugin-dialog";
import { api, type Bootstrap } from "./api";
import { applyAppearance } from "./appearance";
import { useT } from "./i18n";
import ImportPanel from "./ImportPanel";
import PracticePanel from "./PracticePanel";
import StatsPanel from "./StatsPanel";
import SettingsPanel from "./SettingsPanel";
import { findUpdate, installUpdate } from "./updates";
import {
  IconChart,
  IconPractice,
  IconSettings,
} from "./Icons";

type View = "practice" | "stats" | "settings";

/** Version the user chose to postpone, so the prompt is not repeated on every startup. */
const SKIPPED_UPDATE = "kotoba.skipped_update";

export default function MainApp() {
  const [boot, setBoot] = useState<Bootstrap | null>(null);
  const [view, setView] = useState<View>("practice");
  const [dirty, setDirty] = useState(false);
  const [toast, setToast] = useState<string | null>(null);
  const hasLibrary = useRef(false);
  const bootRef = useRef<Bootstrap | null>(null);
  const inFlight = useRef<Promise<void> | null>(null);
  const [startupError, setStartupError] = useState<string | null>(null);

  useEffect(() => {
    if (boot && boot.item_count > 0) hasLibrary.current = true;
    if (boot && boot.item_count === 0 && view === "settings") hasLibrary.current = false;
  }, [boot?.item_count, view]);

  const language = boot?.settings.language ?? "es";
  const t = useT(language);

  const refresh = useCallback(() => {
    if (bootRef.current) {
      return api.bootstrap().then((result) => {
        bootRef.current = result;
        setBoot(result);
      }).catch((error) => setToast(String(error)));
    }
    if (inFlight.current) return inFlight.current;
    setStartupError(null);
    const request = (async () => {
      try {
        const result = await api.bootstrap();
        bootRef.current = result;
        setBoot(result);
      } catch (error) {
        if (bootRef.current) setToast(String(error));
        else setStartupError(String(error) || "Error desconocido");
      } finally {
        inFlight.current = null;
      }
    })();
    inFlight.current = request;
    return request;
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  useEffect(() => {
    const unlisten = listen("library:changed", () => { void refresh(); });
    return () => { void unlisten.then((fn) => fn()); };
  }, [refresh]);

  useEffect(() => {
    const unlisten = listen("settings:changed", () => {
      void refresh();
    });
    return () => {
      void unlisten.then((fn) => fn());
    };
  }, [refresh]);

  useEffect(() => {
    if (view === "stats") {
      void refresh();
    }
  }, [view, refresh]);

  useEffect(() => {
    if (!toast) return;
    const timer = window.setTimeout(() => setToast(null), 4200);
    return () => window.clearTimeout(timer);
  }, [toast]);

  useEffect(() => {
    if (boot && view !== "settings") {
      applyAppearance(boot.settings.theme, boot.settings.font_scale);
    }
  }, [view, boot?.settings.theme, boot?.settings.font_scale]);

  // Update prompt on startup. Only in the installed app: signing and updating a
  // development binary would break the `tauri dev` flow.
  useEffect(() => {
    if (!boot || boot.dev_build) return;
    let alive = true;
    void (async () => {
      try {
        const update = await findUpdate();
        if (!alive || !update) return;
        if (window.localStorage.getItem(SKIPPED_UPDATE) === update.version) {
          await update.close();
          return;
        }

        const win = getCurrentWindow();
        await win.show();
        await win.setFocus();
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
          window.localStorage.setItem(SKIPPED_UPDATE, update.version);
          await update.close();
          return;
        }
        await installUpdate(update);
      } catch {
        // No network or no `latest.json`: do not bother the user at startup.
      }
    })();
    return () => {
      alive = false;
    };
    // `t` changes with the language; the prompt is triggered once per session.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [boot?.dev_build]);

  if (!boot) {
    return (
      <div className="boot">
        {startupError ? (
          <div className="boot-error" role="alert">
            <h1>No se pudo cargar la biblioteca.</h1>
            <p>{startupError}</p>
            <button type="button" onClick={() => { void refresh(); }}>Reintentar</button>
          </div>
        ) : (
          <>
            <span className="boot-seal">言</span>
            <span className="boot-word">kotoba</span>
          </>
        )}
      </div>
    );
  }

  if (boot.item_count === 0 && !hasLibrary.current && view !== "settings") {
    return (
      <ImportPanel
        language={boot.settings.language}
        onConnectAnki={() => setView("settings")}
        onImported={async () => {
          await refresh();
          setView("practice");
        }}
      />
    );
  }

  async function navigate(id: View) {
    if (view === id) return;
    if (view === "settings" && dirty) {
      const discard = await ask(t("¿Descartar los cambios sin guardar y salir de Ajustes?"), {
        kind: "warning",
        okLabel: t("Descartar cambios"),
        cancelLabel: t("Cancelar"),
      });
      if (!discard) return;
      setDirty(false);
    }
    setView(id);
  }

  const nav: { id: View; label: string; Icon: typeof IconPractice }[] = [
    { id: "practice", label: t("Practicar"), Icon: IconPractice },
    { id: "stats", label: t("Progreso"), Icon: IconChart },
    { id: "settings", label: t("Ajustes"), Icon: IconSettings },
  ];

  return (
    <div className="shell">
      <a className="skip-link" href="#main-content">
        {t("Saltar al contenido")}
      </a>

      <aside className="rail">
        <div className="brand">
          <span className="brand-kanji">言葉</span>
          <div className="brand-text">
            <span className="brand-latin">kotoba</span>
            <span className="brand-sub">{t("repaso pasivo")}</span>
          </div>
        </div>

        <nav className="rail-nav" aria-label={t("Secciones")}>
          {nav.map(({ id, label, Icon }) => (
            <button
              key={id}
              type="button"
              className={`nav-item ${view === id ? "active" : ""}`}
              aria-current={view === id ? "page" : undefined}
              onClick={() => void navigate(id)}
            >
              <Icon size={18} />
              {label}
            </button>
          ))}
        </nav>

        <div className="rail-foot">
          <div className="rail-status">
            <span className={`status-dot ${boot.settings.paused ? "paused" : ""}`} />
            {boot.settings.paused ? t("En pausa") : t("Activo")}
          </div>
          <div className="rail-meta">
            {t("{due} pendientes · {new} nuevas", {
              due: boot.stats.due_now,
              new: boot.stats.new_available,
            })}
          </div>
          <div className="rail-meta">
            {t("{min}–{max} min entre retos", {
              min: boot.settings.interval_min_minutes,
              max: boot.settings.interval_max_minutes,
            })}
          </div>
        </div>
      </aside>

      <main className="content" id="main-content" tabIndex={-1}>
        {view === "practice" && (
          <PracticePanel
            settings={boot.settings}
            onSettings={() => setView("settings")}
            onRefresh={refresh}
          />
        )}
        {view === "stats" && (
          <StatsPanel language={language} onPractice={() => setView("practice")} />
        )}
        {view === "settings" && (
          <SettingsPanel
            boot={boot}
            onChanged={refresh}
            onDirtyChange={setDirty}
            onToast={setToast}
          />
        )}
      </main>

      {toast && (
        <div className="toast" role="status" aria-live="polite">
          {toast}
        </div>
      )}
    </div>
  );
}
