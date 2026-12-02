import { useEffect, useRef, useState } from "react";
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
};

const TARGETS: Target[] = [
  { key: "reading", label: "Lectura", required: true },
  { key: "kanji", label: "Kanji" },
  { key: "meaning", label: "Significado", required: true },
  { key: "gloss", label: "Glosa de kanji" },
  { key: "audio", label: "Audio" },
  { key: "uid", label: "UID" },
  { key: "tags", label: "Etiquetas" },
  { key: "lesson", label: "Lección" },
  { key: "category", label: "Subapartado" },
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
  return mapping.reading !== null && mapping.meaning !== null;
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
  return (
    <section className="mapping-section">
      <div className="mapping-head">
        <div>
          <h3>{title}</h3>
          <p className="muted small">{subtitle}</p>
        </div>
      </div>

      {columns.length > 0 && (
        <div className="mapping-preview">
          <span className="mapping-caption">{t("Filas de ejemplo")}</span>
          <div className="mapping-table-wrap">
            <table>
              <thead>
                <tr>
                  {columns.map((column, index) => (
                    <th key={`${column}-${index}`}>
                      {index + 1} · {column}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {sample.map((row, rowIndex) => (
                  <tr key={rowIndex}>
                    {columns.map((_, index) => (
                      <td key={index}>{row[index] ?? ""}</td>
                    ))}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>
      )}

      <div className="mapping-grid">
        {TARGETS.map((target) => (
          <label className="mapping-field" key={target.key}>
            <span>
              {t(target.label)}
              {target.required && <strong className="required"> *</strong>}
            </span>
            <select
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
                  {index + 1} · {column}
                </option>
              ))}
            </select>
          </label>
        ))}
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
    : inspection.note_types.every((noteType) =>
        isValid(noteMappings[noteType.mid] ?? emptyMapping()),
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
      aria-modal="true"
      aria-label={t("Mapear campos")}
      onKeyDown={(event) => {
        if (event.key === "Escape" && !pickerOpen.current && !busy) {
          event.preventDefault();
          event.stopPropagation();
          onCancel();
        }
        if (event.key !== "Tab") return;
        const elements = Array.from(event.currentTarget.querySelectorAll<HTMLElement>(
          'button:not([disabled]), select:not([disabled]), input:not([disabled]), [tabindex]:not([tabindex="-1"])',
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
            <h2>{t("Mapear campos")}</h2>
            <p className="muted">
              {t(
                "Asigna cada dato de kotoba a una columna del mazo. Lectura y significado son obligatorios.",
              )}
            </p>
          </div>
          <button
            type="button"
            className="popup-close"
            onClick={onCancel}
            aria-label={t("Cancelar")}
          >
            <IconClose size={14} />
          </button>
        </header>

        <div className="mapping-scroll">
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
          <span className="muted small">
            {valid
              ? t(reviewing ? "Listo para guardar los mapeos." : "Listo para importar.")
              : t("Selecciona lectura y significado para continuar.")}
          </span>
          <div className="mapping-buttons">
            <button type="button" className="ghost" onClick={onCancel}>
              {t("Cancelar")}
            </button>
            <button
              type="button"
              className="primary"
              disabled={!valid || busy}
              onClick={() => void onImport(mapping)}
            >
              {busy ? t(reviewing ? "Guardando…" : "Importando…") : t(reviewing ? "Guardar mapeos y sincronizar" : "Importar con este mapeo")}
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
