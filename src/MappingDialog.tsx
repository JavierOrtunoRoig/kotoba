import { useId, useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { open } from "@tauri-apps/plugin-dialog";
import type {
  FieldMapping,
  ImportInspection,
  ImportMapping,
  NoteTypeInfo,
} from "./api";
import { useT, type Language } from "./i18n";
import { IconClose } from "./Icons";

type Props = {
  inspection: ImportInspection;
  language: Language;
  busy?: boolean;
  reviewing?: boolean;
  error?: string | null;
  returnFocus?: HTMLElement | null;
  onCancel: () => void;
  onImport: (mapping: ImportMapping) => void | Promise<void>;
};

type Target = {
  key: keyof FieldMapping;
  label: string;
  required?: boolean;
  hint: string;
};

const MAIN_FIELDS: Target[] = [
  { key: "reading", label: "Lectura", required: true, hint: "Pronunciación en kana · たべる" },
  { key: "meaning", label: "Significado", required: true, hint: "Traducción · comer" },
  { key: "kanji", label: "Kanji", hint: "Escritura japonesa · 食べる" },
  { key: "audio", label: "Audio", hint: "Grabación · [sound:taberu.mp3]" },
];

const ADVANCED_FIELDS: Target[] = [
  { key: "gloss", label: "Glosa de kanji", hint: "Significado del carácter · 食 = comida" },
  { key: "uid", label: "UID", hint: "Identificador único de la nota" },
  { key: "tags", label: "Etiquetas", hint: "Palabras clave · JLPT N5" },
  { key: "lesson", label: "Lección", hint: "Unidad del curso · 3" },
  { key: "category", label: "Subapartado", hint: "Grupo dentro de la lección · Verbos" },
];

function emptyMapping(): FieldMapping {
  return {
    reading: null,
    kanji: null,
    meaning: null,
    gloss: null,
    audio: null,
    uid: null,
    tags: null,
    lesson: null,
    category: null,
  };
}

function withDefaults(mapping?: FieldMapping | null): FieldMapping {
  return { ...emptyMapping(), ...(mapping ?? {}) };
}

function isValid(mapping: FieldMapping): boolean {
  return mapping.reading !== null && mapping.meaning !== null && mapping.reading !== mapping.meaning;
}

function MappingSection({
  title,
  subtitle,
  columns,
  sample,
  mapping,
  onChange,
  t,
}: {
  title: string;
  subtitle: string;
  columns: string[];
  sample: string[][];
  mapping: FieldMapping;
  onChange: (mapping: FieldMapping) => void;
  t: ReturnType<typeof useT>;
}) {
  const sectionId = useId();
  const [row, setRow] = useState(0);
  const examples = columns.map((_, i) => sample.find(values => values[i]?.trim())?.[i]?.slice(0, 60));
  function value(key: keyof FieldMapping) {
    const column = mapping[key];
    return column === null ? "" : sample[row]?.[column] ?? "";
  }
  function field(target: Target) {
    return (
      <label className="mapping-field" key={target.key}>
        <span>
          {t(target.label)}
          {target.required && <strong className="required"> *</strong>}
        </span>
        <span id={`${sectionId}-${target.key}`} className="muted">{t(target.hint)}</span>
        <select
          aria-describedby={`${sectionId}-${target.key}`}
          aria-required={target.required}
          aria-invalid={target.required && mapping.reading !== null && mapping.reading === mapping.meaning}
          value={mapping[target.key] ?? ""}
          aria-label={t(target.label)}
          onChange={(event) => {
            const value = event.currentTarget.value;
            onChange({
              ...mapping,
              [target.key]: value === "" ? null : Number(value),
            });
          }}
        >
          <option value="">{t("Sin asignar")}</option>
          {columns.map((column, index) => (
            <option key={`${target.key}-${index}`} value={index}>
              {index + 1} · {column}{examples[index] && ` — ${examples[index]}`}
            </option>
          ))}
        </select>
      </label>
    );
  }
  return (
    <section className="mapping-section">
      <div className="mapping-head">
        <div>
          <h3>{title}</h3>
          <p className="muted small">{subtitle}</p>
        </div>
      </div>

      <div className="mapping-layout">
        <div>
          <div className="mapping-grid">{MAIN_FIELDS.map(field)}</div>
          <details className="mapping-more">
            <summary>{t("Campos avanzados (opcionales)")}</summary>
            <div className="mapping-grid">{ADVANCED_FIELDS.map(field)}</div>
          </details>
        </div>
        {sample.length > 0 && (
          <aside className="mapping-preview">
            <span className="small muted">{t("Vista previa")} · {row + 1}/{sample.length}</span>
            <div aria-live="polite">
              {value("kanji") && <strong lang="ja">{value("kanji")}</strong>}
              <div lang="ja">{value("reading") || t("Lectura")}</div>
              <div>{value("meaning") || t("Significado")}</div>
              {value("audio") && <small>{value("audio")}</small>}
            </div>
            {sample.length > 1 && (
              <button type="button" className="ghost" onClick={() => setRow((row + 1) % sample.length)}>
                {t("Siguiente ejemplo")}
              </button>
            )}
          </aside>
        )}
      </div>
    </section>
  );
}

export default function MappingDialog({
  inspection,
  language,
  busy = false,
  reviewing = false,
  error,
  returnFocus,
  onCancel,
  onImport,
}: Props) {
  const t = useT(language);
  const dialogRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (busy) dialogRef.current?.focus();
    else if (document.activeElement === dialogRef.current) submitRef.current?.focus();
  }, [busy]);
  const submitRef = useRef<HTMLButtonElement>(null);
  const pickerOpen = useRef(false);
  useEffect(() => {
    const previous = returnFocus ?? document.activeElement as HTMLElement | null;
    dialogRef.current?.querySelector<HTMLElement>("select, button")?.focus();
    return () => { if (previous?.isConnected) previous.focus(); };
  }, []);
  const [txtMapping, setTxtMapping] = useState<FieldMapping>(() =>
    withDefaults(inspection.suggested),
  );
  const [noteMappings, setNoteMappings] = useState<Record<number, FieldMapping>>(
    () =>
      Object.fromEntries(
        inspection.note_types.map((noteType) => [
          noteType.mid,
          withDefaults(noteType.suggested),
        ]),
      ),
  );
  const [mediaFolder, setMediaFolder] = useState(
    () => inspection.media_folder ?? "",
  );

  const isTxt = inspection.kind === "txt";
  const valid = isTxt
    ? isValid(txtMapping)
    : inspection.note_types.length > 0 && inspection.note_types.every((noteType) =>
        isValid(noteMappings[noteType.mid] ?? emptyMapping()),
      );

  const duplicate = (isTxt ? [txtMapping] : Object.values(noteMappings)).some(
    fields => fields.reading !== null && fields.reading === fields.meaning,
  );

  const mapping: ImportMapping = isTxt
    ? {
        txt: txtMapping,
        note_types: [],
        media_folder: mediaFolder.trim() || null,
      }
    : {
        txt: null,
        note_types: inspection.note_types.map(
          (noteType: NoteTypeInfo) => ({
            mid: noteType.mid,
            mapping: noteMappings[noteType.mid] ?? emptyMapping(),
          }),
        ),
        media_folder: null,
      };

  async function pickMediaFolder() {
    pickerOpen.current = true;
    try {
      const selected = await open({ directory: true, multiple: false });
      if (typeof selected === "string") setMediaFolder(selected);
    } catch {
      // Canceling the dialog is not an error.
    } finally {
      pickerOpen.current = false;
    }
  }

  return createPortal(
    <div
      ref={dialogRef}
      className="mapping-overlay"
      role="dialog"
      tabIndex={-1}
      aria-busy={busy}
      aria-modal="true"
      aria-label={t("Revisar campos del mazo")}
      onKeyDown={(event) => {
        if (busy) {
          if (event.key === "Tab" || event.key === "Escape") event.preventDefault();
          return;
        }
        if (event.key === "Escape" && !pickerOpen.current) {
          event.preventDefault();
          event.stopPropagation();
          onCancel();
        }
        if (event.key !== "Tab") return;
        const elements = Array.from(event.currentTarget.querySelectorAll<HTMLElement>(
          'summary, button:not([disabled]), select:not([disabled]), input:not([disabled]), [tabindex]:not([tabindex="-1"])',
        ));
        const first = elements[0];
        const last = elements[elements.length - 1];
        if (!first || !last) return;
        if (event.shiftKey && document.activeElement === first) {
          event.preventDefault();
          last.focus();
        } else if (!event.shiftKey && document.activeElement === last) {
          event.preventDefault();
          first.focus();
        }
      }}
    >
      <div className="mapping-card">
        <header className="mapping-top">
          <div>
            <span className="eyebrow">{inspection.deck_name}</span>
            <h2>{t("Revisar campos del mazo")}</h2>
            <p className="muted">
              {t(
                "Asigna cada dato de kotoba a una columna del mazo. Lectura y significado son obligatorios.",
              )}
            </p>
          </div>
          <button
            type="button"
            className="popup-close"
            disabled={busy} onClick={onCancel}
            aria-label={t("Cancelar")}
          >
            <IconClose size={14} />
          </button>
        </header>

        <div className="mapping-scroll" inert={busy}>
          {isTxt ? (
            <>
              <MappingSection
                title={inspection.deck_name}
                subtitle={`${inspection.total_notes} ${t("notas")} · ${inspection.columns.length} ${t("columnas")}`}
                columns={inspection.columns}
                sample={inspection.sample}
                mapping={txtMapping}
                onChange={setTxtMapping}
                t={t}
              />

              <section className="mapping-section mapping-media">
                <div className="mapping-head">
                  <div>
                    <h3>{t("Carpeta de medios")}</h3>
                    <p className="muted small">
                      {t(
                        "Los audios de [sound: …] se copian desde esta carpeta. Si está vacía, se usa la carpeta hermana con el nombre del .txt.",
                      )}
                    </p>
                  </div>
                </div>
                <div className="mapping-media-row">
                  <input
                    type="text"
                    readOnly
                    value={mediaFolder}
                    aria-label={t("Carpeta de medios")}
                    placeholder={t("Carpeta hermana con el nombre del .txt")}
                  />
                  <button
                    type="button"
                    className="ghost"
                    onClick={() => void pickMediaFolder()}
                  >
                    {t("Elegir carpeta…")}
                  </button>
                  {mediaFolder && (
                    <button
                      type="button"
                      className="ghost"
                      onClick={() => setMediaFolder("")}
                    >
                      {t("Quitar")}
                    </button>
                  )}
                </div>
              </section>
            </>
          ) : (
            inspection.note_types.map((noteType) => (
              <MappingSection
                key={noteType.mid}
                title={noteType.name || `${t("Tipo de nota")} ${noteType.mid}`}
                subtitle={`${noteType.count} ${t("notas")} · ${noteType.fields.length} ${t("columnas")}`}
                columns={noteType.fields}
                sample={noteType.sample}
                mapping={noteMappings[noteType.mid] ?? emptyMapping()}
                onChange={(next) =>
                  setNoteMappings((current) => ({
                    ...current,
                    [noteType.mid]: next,
                  }))
                }
                t={t}
              />
            ))
          )}
        </div>

        <footer className="mapping-actions">
          <span className="muted small" role="status">
            {busy ? t(reviewing ? "Guardando…" : "Importando…") : duplicate
              ? t("Elige columnas distintas para lectura y significado.")
              : valid
              ? t(reviewing ? "Listo para guardar los mapeos." : "Listo para importar.")
              : t("Selecciona lectura y significado para continuar.")}
          </span>
          <div className="mapping-buttons">
            <button type="button" className="ghost" disabled={busy} onClick={onCancel}>
              {t("Cancelar")}
            </button>
            <button
              type="button"
              className="primary"
              ref={submitRef}
              disabled={!valid || busy}
              onClick={() => void onImport(mapping)}
            >
              {busy ? t(reviewing ? "Guardando…" : "Importando…") : t(reviewing ? "Guardar mapeos y sincronizar" : "Importar mazo")}
            </button>
          </div>
        </footer>
        {error && (
          <p className="inline-error mapping-error" role="alert">
            {error}
          </p>
        )}
      </div>
    </div>,
    document.body,
  );
}
