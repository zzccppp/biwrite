// Typed wrappers around Tauri commands and events.
// The webview only ever sends document text and receives segment data;
// file paths are chosen in native dialogs on the Rust side.

import { Channel, invoke } from "@tauri-apps/api/core";
import { emit, listen, type UnlistenFn } from "@tauri-apps/api/event";
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import type { Exhibit, ExhibitAsk } from "./exhibit";
import type { GlossaryQuestion } from "./glossaryClose";
import type {
  Effort,
  TestAnswer,
  PaperView,
  MissingImage,
  DownloadedImage,
  AppliedMirrorFix,
  ApplyMirrorFixRequest,
  AssistEvent,
  AssistRequest,
  AssistStarted,
  AttachmentView,
  BuildView,
  CacheView,
  CheckRequest,
  Tidied,
  ClearedView,
  Direction,
  DiskView,
  ExportView,
  Fill,
  GlossaryEntry,
  Hunk,
  InstalledView,
  KeyEntry,
  KeyStatus,
  LogSettings,
  LogView,
  MirrorSaved,
  Mode,
  PdfBox,
  PdfLang,
  ProjectCopy,
  ProjectFiles,
  ProjectSources,
  ProjectTranslateView,
  ProjectView,
  PromptView,
  ProviderConfig,
  Range16,
  ReferenceView,
  RequestRecord,
  RevertMirrorFixRequest,
  SavedView,
  SegmentState,
  SentencesView,
  SessionUsage,
  Opened,
  SessionView,
  SettingsView,
  SkillInfo,
  MaterialEntry,
  MaterialsView,
  Snapshot,
  SqueezeEvent,
  SqueezeView,
  SyncHit,
  TemplateView,
  TexStatus,
  UpdateProgress,
  UpdatesView,
} from "./types";

export const ipc = {
  getSession: () => invoke<SessionView>("get_session"),
  /** Which open files changed on disk elsewhere; `null` if `document` is no longer open. */
  checkDisk: (document: number) => invoke<DiskView | null>("check_disk", { document }),
  /** How the document ("document") or its paired file ("mirror") changed on
   * disk since it was read or last written, to look at. */
  diskDiff: (which: "document" | "mirror") => invoke<Hunk[]>("disk_diff", { which }),
  /** Don't load those versions: not reported again (saving still asks). */
  ignoreDisk: (document: number, which: DiskView) => invoke<void>("ignore_disk", { document, which }),
  /** The document's text on disk, to put in the editor (own language edited); nothing changes until `adoptDisk`. */
  reloadDocument: (document: number) => invoke<string | null>("reload_document", { document }),
  /** The editor holds `text` from `reloadDocument`: it becomes the file's known text if the disk still reads so. */
  adoptDisk: (document: number, text: string) =>
    invoke<SessionView["lineEnding"] | null>("adopt_disk", { document, text }),
  /** Open the document again from disk, with its paired file. */
  reopenFile: (document: number) => invoke<SessionView | null>("reopen_file", { document }),
  /** Pair again with the paired file as on disk; the editor keeps `text`. */
  reloadMirror: (text: string, document: number) =>
    invoke<SessionView | null>("reload_mirror", { text, document }),
  openFile: () => invoke<SessionView | null>("open_file"),
  newWindow: () => invoke<void>("new_window"),
  /** Tell the other windows the settings changed (they read them again). */
  announceSettings: () => emit("settings-changed", getCurrentWebviewWindow().label),
  // `document` (Snapshot.document) says which document `text` is for.
  /** `overwrite`: also over a version changed on disk elsewhere (else refused, see `isChangedOnDisk`);
   * `overwriteMirror`: the paired file too (else its write is refused). */
  saveFile: (text: string, document: number, overwrite = false, overwriteMirror = false) =>
    invoke<SavedView | null>("save_file", { text, document, overwrite, overwriteMirror }),
  saveFileAs: (text: string, document: number) => invoke<SavedView | null>("save_file_as", { text, document }),
  /** Save As into a new folder with the files the paper builds with. `title` heads the folder dialog. */
  saveProjectAs: (text: string, document: number, title: string) =>
    invoke<ProjectCopy | null>("save_project_as", { text, document, title }),
  /** `null`: the text was for a document replaced meanwhile, and was dropped. */
  updateDocument: (text: string, document: number) =>
    invoke<Snapshot | null>("update_document", { text, document }),
  setMode: (mode: Mode, text: string, document: number) =>
    invoke<Snapshot | null>("set_mode", { mode, text, document }),
  retranslateSegment: (id: number) => invoke<void>("retranslate_segment", { id }),
  retranslateAll: () => invoke<void>("retranslate_all"),
  /** The paragraph at `pos` and its sentences, as a PDF click finds them. */
  sourceSentences: (text: string, pos: number) => invoke<SentencesView | null>("source_sentences", { text, pos }),
  /** Translate the edited paragraphs waiting out the translation delay now; returns how many. */
  translateHeld: () => invoke<number>("translate_held"),
  setAutoTranslate: (on: boolean) => invoke<void>("set_auto_translate", { on }),
  setDirty: (dirty: boolean) => invoke<void>("set_dirty", { dirty }),
  /** `keep`: swap now, untranslated paragraphs stay as they are. */
  swapLanguages: (text: string, document: number, keep = false) =>
    invoke<SessionView>("swap_languages", { text, document, keep }),
  /**
   * Read the file as written in the other language (a Chinese file opened
   * as English). `onlyIfNeeded`: only when its text plainly is; `null`
   * when nothing changed.
   */
  retargetLanguage: (text: string, document: number, onlyIfNeeded: boolean) =>
    invoke<SessionView | null>("retarget_language", { text, document, onlyIfNeeded }),
  /** Translate what is left; returns how many paragraphs were taken up. */
  continueTranslation: (text: string, document: number) => invoke<number>("continue_translation", { text, document }),
  exportBilingual: (text: string, document: number) => invoke<ExportView | null>("export_bilingual", { text, document }),
  /** Open a known link ("skill", "repo", "releases") in the browser. */
  openLink: (name: "skill" | "repo" | "releases") => invoke<void>("open_link", { name }),
  /** The user guide on GitHub, in the browser. */
  openManual: (lang: "en" | "zh") => invoke<void>("open_manual", { lang }),
  /** The tray menu in the interface language. */
  setTrayLanguage: (lang: "en" | "zh") => invoke<void>("set_tray_language", { lang }),
};

/** Glossary commands. CSV files are picked in native dialogs on the Rust side. */
export const glossaryIpc = {
  get: () => invoke<GlossaryEntry[]>("get_glossary"),
  setDirty: (dirty: boolean) => invoke<void>("set_glossary_dirty", { dirty }),
  close: () => invoke<void>("close_glossary"),
  onClose: (ask: (question: GlossaryQuestion) => void) =>
    getCurrentWebviewWindow().listen<GlossaryQuestion>("glossary-close-requested", (e) => ask(e.payload)),
  acknowledgeClose: (id: number) => invoke<boolean>("acknowledge_glossary_close", { id }),
  answerClose: (id: number, proceed: boolean) => invoke<void>("answer_glossary_close", { id, proceed }),
  save: (entries: GlossaryEntry[]) => invoke<GlossaryEntry[]>("save_glossary", { entries }),
  importCsv: () => invoke<GlossaryEntry[] | null>("import_glossary"),
  exportCsv: () => invoke<string | null>("export_glossary"),
};

/** Settings commands. API keys only ever travel *to* Rust (write-only). */
export type CcStatus = "available" | "unknown" | "unavailable" | "missing" | "unsupported" | "invalid" | "quota" | "model" | "rate" | "server" | "network" | "timeout" | "rejected" | "testing" | "passed" | "imported";
export type CcProgress = { id: number; status: CcStatus };
export type CcScan = {
  token: string;
  found: boolean;
  skipped: number;
  rows: (CcProgress & { site: string; host: string; model: string; kind: string; keyTail: string; imported: boolean; reason: string })[];
};
export const ccauth = {
  link: (kind: "repo" | "download") => invoke<void>("ccauth_link", { kind }),
  scan: (file: boolean) => invoke<CcScan | null>("ccauth_scan", { export: file }),
  cancel: (token: string) => invoke<void>("ccauth_cancel", { token }),
  import: (token: string, ids: number[], update: (event: CcProgress) => void) => {
    const progress = new Channel<CcProgress>();
    progress.onmessage = update;
    return invoke<CcProgress[]>("ccauth_import", { token, ids, progress });
  },
};

export const settingsIpc = {
  get: () => invoke<SettingsView>("get_settings"),
  saveProvider: (provider: ProviderConfig) => invoke<[SettingsView, string]>("save_provider", { provider }),
  deleteProvider: (id: string) => invoke<SettingsView>("delete_provider", { id }),
  /** Replace the provider's keys with the pasted ones (one per line). */
  setApiKey: (id: string, key: string) => invoke<SettingsView>("set_api_key", { id, key }),
  /** Add the pasted keys to the provider's pool. */
  addApiKeys: (id: string, keys: string) => invoke<SettingsView>("add_api_keys", { id, keys }),
  removeApiKey: (id: string, number: number, tail: string) =>
    invoke<SettingsView>("remove_api_key", { id, number, tail }),
  clearApiKey: (id: string) => invoke<SettingsView>("clear_api_key", { id }),
  keyStatus: (id: string) => invoke<KeyStatus[] | null>("key_status", { id }),
  /** The pool with names and live state (reads the keychain). */
  listKeys: (id: string) => invoke<KeyEntry[]>("list_api_keys", { id }),
  renameKey: (id: string, fingerprint: string, name: string) =>
    invoke<SettingsView>("rename_api_key", { id, fingerprint, name }),
  /** A new key in place of key `number` (its tail checked), keeping its name. */
  replaceKey: (id: string, number: number, tail: string, key: string) =>
    invoke<SettingsView>("replace_api_key", { id, number, tail, key }),
  testKey: (id: string, fingerprint: string) => invoke<TestAnswer>("test_api_key", { id, fingerprint }),
  squeezeStatus: (id: string) => invoke<SqueezeView>("squeeze_status", { id }),
  squeezeStart: (id: string) => invoke<SqueezeView>("squeeze_start", { id }),
  squeezeStop: (id: string) => invoke<SqueezeView>("squeeze_stop", { id }),
  squeezeResumeKey: (id: string, fingerprint: string) => invoke<SqueezeView>("squeeze_resume_key", { id, fingerprint }),
  setKeepAlive: (on: boolean) => invoke<SettingsView>("set_keep_alive", { on }),
  setKeepAliveForever: (on: boolean) => invoke<SettingsView>("set_keep_alive_forever", { on }),
  setKeepAliveRejoin: (on: boolean) => invoke<SettingsView>("set_keep_alive_rejoin", { on }),
  setKeepAliveFailureLimit: (limit: number) => invoke<SettingsView>("set_keep_alive_failure_limit", { limit }),
  /** Accept and Revert with the model's help and a build (LaTeX), or as they are. */
  setAssistedApply: (on: boolean) => invoke<SettingsView>("set_assisted_apply", { on }),
  setBatchSize: (size: number) => invoke<SettingsView>("set_batch_size", { size }),
  setTranslateDelay: (seconds: number) => invoke<SettingsView>("set_translate_delay", { seconds }),
  setMatchPool: (on: boolean) => invoke<SettingsView>("set_match_pool", { on }),
  setCheckUpdates: (on: boolean) => invoke<SettingsView>("set_check_updates", { on }),
  setCloseToTray: (on: boolean) => invoke<SettingsView>("set_close_to_tray", { on }),
  setKeysInFile: (on: boolean) => invoke<SettingsView>("set_keys_in_file", { on }),
  setKeyIgnored: (id: string, fingerprint: string, ignored: boolean) =>
    invoke<SettingsView>("set_key_ignored", { id, fingerprint, ignored }),
  copyApiKey: (id: string, fingerprint: string) => invoke<void>("copy_api_key", { id, fingerprint }),
  setSqueezeEffort: (effort: Effort) => invoke<SettingsView>("set_squeeze_effort", { effort }),
  setPacing: (keepAliveMinutes: number, squeezeSeconds: number, squeezeEnough: number) =>
    invoke<SettingsView>("set_pacing", { keepAliveMinutes, squeezeSeconds, squeezeEnough }),
  /** Save the pool (names and keys) to a file picked in Rust. */
  exportKeys: (id: string) => invoke<string | null>("export_api_keys", { id }),
  importKeys: (id: string) => invoke<SettingsView | null>("import_api_keys", { id }),
  setAssistantProvider: (id: string) => invoke<SettingsView>("set_assistant_provider", { id }),
  setActive: (id: string) => invoke<SettingsView>("set_active_provider", { id }),
  test: (id: string) => invoke<TestAnswer>("test_provider", { id }),
  listModels: (id: string, provider?: ProviderConfig, key?: string) =>
    invoke<string[]>("list_provider_models", { id, provider, key: key?.trim() || null }),
  setConcurrency: (concurrency: number) => invoke<SettingsView>("set_concurrency", { concurrency }),
  setDocNote: (note: string) => invoke<void>("set_doc_note", { note }),
  getPrompt: (direction: Direction) => invoke<PromptView>("get_prompt", { direction }),
  savePrompt: (direction: Direction, text: string) => invoke<PromptView>("save_prompt", { direction, text }),
  revealPrompts: () => invoke<void>("reveal_prompts"),
  getCache: () => invoke<CacheView>("get_cache"),
  clearCache: () => invoke<ClearedView>("clear_cache"),
  revealLogs: () => invoke<void>("reveal_logs"),
};

/** Writing assistant: background jobs, reference images, the skill. */
export const assistIpc = {
  start: (request: AssistRequest) => invoke<AssistStarted>("assist_start", { request }),
  cancel: (id: number) => invoke<void>("assist_cancel", { id }),
  /** Make the document compile: TeX's errors go to the model, a few rounds at most. */
  fix: (text: string, instruction: string) => invoke<AssistStarted>("assist_fix", { request: { text, instruction } }),
  /** Diagnose and repair the translated (mirror) PDF without touching the source document. */
  fixMirror: (text: string, document: number, instruction: string) =>
    invoke<AssistStarted>("assist_fix_mirror", { request: { text, document, instruction } }),
  /** Apply user-selected translated-PDF fixes to engine/cache (never source). */
  applyMirrorFix: (request: ApplyMirrorFixRequest) =>
    invoke<AppliedMirrorFix>("assist_apply_mirror_fix", { request }),
  /** Revert applied translated-PDF fixes back to their prior translations and preamble. */
  revertMirrorFix: (request: RevertMirrorFixRequest) =>
    invoke<number>("assist_revert_mirror_fix", { request }),
  /** Check (and repair) an answer before it is applied; the result comes as an event. */
  check: (request: CheckRequest) => invoke<void>("assist_check", { request }),
  checkCancel: (id: number) => invoke<void>("assist_check_cancel", { id }),
  /** Which lines an inserted figure added before \begin{document} can go
   * with it, `text` being the document without the figure. */
  tidy: (text: string, lines: string) => invoke<Tidied>("assist_tidy", { request: { text, lines } }),
  /** The PDF a figure job made. */
  figurePdf: (id: number) => invoke<ArrayBuffer>("figure_pdf", { id }),
  /** Save a copy of a figure job's file (`png`: the preview drawn as PNG). */
  figureSave: (id: number, kind: "pdf" | "pptx" | "png", png: number[] | null = null) =>
    invoke<string | null>("figure_save", { id, kind, png }),
  /** Hand the engine an approved translation before the edit is applied. */
  offer: (source: string, translation: string) => invoke<void>("assist_offer", { source, translation }),
  attachImage: () => invoke<AttachmentView | null>("attach_image"),
  /** A reference paper or text from a file (.tex, .md, .txt). */
  loadReference: () => invoke<ReferenceView | null>("load_reference"),
  dropAttachment: (id: number) => invoke<void>("drop_attachment", { id }),
  getSkill: () => invoke<SkillInfo>("get_skill"),
  updateSkill: () => invoke<SkillInfo>("update_skill"),
  chooseSkillFolder: () => invoke<SkillInfo | null>("choose_skill_folder"),
  resetSkillFolder: () => invoke<SkillInfo>("reset_skill_folder"),
  revealSkill: () => invoke<void>("reveal_skill"),
  /** The author's own materials, in the folders of the skill's. */
  materials: () => invoke<MaterialsView>("materials_get"),
  /** The papers and figures of the materials, to take as references. */
  listMaterials: () => invoke<MaterialEntry[]>("materials_list"),
  materialText: (path: string) => invoke<ReferenceView>("materials_text", { path }),
  materialImage: (path: string) => invoke<AttachmentView>("materials_image", { path }),
  materialPdf: (path: string) => invoke<ArrayBuffer>("materials_pdf", { path }),
  /** A PowerPoint figure as a PDF (LibreOffice converts it). */
  materialPptx: (path: string) => invoke<ArrayBuffer>("materials_pptx", { path }),
  /** A reference image drawn here (a PDF's first page), as a PNG in base64. */
  attachImageData: (name: string, png: string) => invoke<AttachmentView>("attach_image_data", { name, png }),
  revealMaterials: () => invoke<void>("materials_reveal"),
};

/** LaTeX: builds, the PDF, SyncTeX, project files and templates. Folders
 * and files are chosen in native dialogs on the Rust side. */
export const latexIpc = {
  status: (refresh = false) => invoke<TexStatus>("latex_status", { refresh }),
  setCompileOnSave: (on: boolean) => invoke<void>("latex_set_compile_on_save", { on }),
  chooseBin: () => invoke<TexStatus>("latex_choose_bin"),
  resetBin: () => invoke<TexStatus>("latex_reset_bin"),
  project: () => invoke<ProjectView | null>("latex_project"),
  files: (paperOnly: boolean, hidden: string[]) => invoke<ProjectFiles | null>("latex_files", { paperOnly, hidden }),
  sources: () => invoke<ProjectSources | null>("latex_sources"),
  revealFile: (file: string) => invoke<void>("latex_reveal_file", { file }),
  /** Open another .tex file of the project (relative to its folder). */
  open: (file: string) => invoke<SessionView | null>("latex_open", { file }),
  openFolder: () => invoke<Opened | null>("latex_open_folder"),
  compile: (lang: PdfLang, text: string, document: number) =>
    invoke<BuildView>("latex_compile", { lang, text, document }),
  cancel: (lang: PdfLang) => invoke<void>("latex_cancel", { lang }),
  pdf: (lang: PdfLang) => invoke<ArrayBuffer>("latex_pdf", { lang }),
  revealPdf: (lang: PdfLang) => invoke<void>("latex_reveal_pdf", { lang }),
  savePdf: (lang: PdfLang) => invoke<string | null>("latex_save_pdf", { lang }),
  /** Save the Chinese version as a .tex that compiles on its own. */
  exportTex: (text: string, document: number) => invoke<string | null>("latex_export_tex", { text, document }),
  /** Pictures the document names that are not on disk, with their web addresses. */
  missingImages: (text: string) => invoke<MissingImage[]>("latex_missing_images", { text }),
  /** Download them into the folder TeX runs in (new files only). */
  downloadImages: (text: string) => invoke<DownloadedImage[]>("latex_download_images", { text }),
  /** The whole paper around the open document, for the translation pane. */
  paper: (text: string) => invoke<PaperView | null>("latex_paper", { text }),
  /** Translate every file of the LaTeX project in the background (incremental via cache). */
  projectTranslateStart: () => invoke<ProjectTranslateView>("project_translate_start"),
  projectTranslateStop: () => invoke<ProjectTranslateView | null>("project_translate_stop"),
  projectTranslateStatus: () => invoke<ProjectTranslateView | null>("project_translate_status"),
  /** The whole paper of a project of several files saved as one .tex file. */
  saveFlat: (text: string, document: number) => invoke<string | null>("latex_save_flat", { text, document }),
  /** The same, into a new folder with the files the paper builds with. */
  exportProject: (text: string, document: number, title: string) =>
    invoke<ProjectCopy | null>("latex_export_project", { text, document, title }),
  inverse: (
    lang: PdfLang,
    page: number,
    x: number,
    y: number,
    span: string,
    click: number,
    text: string,
    document: number,
  ) => invoke<SyncHit | null>("latex_inverse", { lang, page, x, y, span, click, text, document }),
  forward: (lang: PdfLang, offset: number, text: string, document: number) =>
    invoke<PdfBox[]>("latex_forward", { lang, offset, text, document }),
  locate: (text: string, line: number, span: string, click: number) =>
    invoke<Range16>("latex_locate", { text, line, span, click }),
  goto: (lang: PdfLang, line: number, text: string) => invoke<Range16 | null>("latex_goto", { lang, line, text }),
  templates: () => invoke<TemplateView[]>("latex_templates"),
  newPaper: (id: string) => invoke<Opened | null>("latex_new_paper", { id }),
  importTemplate: (zip: boolean) => invoke<TemplateView | null>("latex_import_template", { zip }),
  exportTemplate: () => invoke<string | null>("latex_export_template"),
  deleteTemplate: (id: string) => invoke<void>("latex_delete_template", { id }),
  revealTemplates: () => invoke<void>("latex_reveal_templates"),
};

/** A figure or table shown on its own (see exhibit.ts). */
export const exhibitIpc = {
  /** In a window of its own (`popout`), else `here`, in the window that asks. */
  show: (ask: ExhibitAsk, popout: boolean, text: string, document: number) =>
    invoke<{ here: Exhibit | null; needsPdf: boolean }>("exhibit_show", { ask, popout, text, document }),
  /** What this window shows. */
  get: () => invoke<Exhibit | null>("exhibit_get"),
  data: (id: number, part: number) => invoke<ArrayBuffer>("exhibit_data", { id, part }),
  reveal: (id: number, part: number) => invoke<void>("exhibit_reveal", { id, part }),
  pin: (on: boolean) => invoke<void>("exhibit_pin", { on }),
  pop: () => invoke<void>("exhibit_pop"),
  dock: () => invoke<void>("exhibit_dock"),
  closeWindow: () => invoke<void>("exhibit_close"),
  onChanged: (changed: () => void) => getCurrentWebviewWindow().listen("exhibit-changed", changed),
};

/** The open document's pair: a file in the other language kept in step. */
export const pairIpc = {
  /** Pair with a file the user picks (its paragraphs become the translations). */
  importMirror: (text: string, document: number) => invoke<SessionView | null>("import_mirror", { text, document }),
  /** Save the translation as a file of its own, paired with the document. */
  saveTranslation: (text: string, document: number) => invoke<SessionView | null>("save_translation", { text, document }),
  close: () => invoke<void>("close_mirror"),
  /** Write the paired file once its translations arrived (`overwrite`: also over changes made to it elsewhere). */
  write: (overwrite = false) => invoke<MirrorSaved | null>("write_mirror", { overwrite }),
};

/** Updates from BiWrite's GitHub releases (pre-releases are branch builds). */
export const updateIpc = {
  list: () => invoke<UpdatesView>("list_releases"),
  install: (tag: string) => invoke<InstalledView>("install_release", { tag }),
  relaunch: () => invoke<void>("relaunch"),
  progress: () => invoke<UpdateProgress | null>("update_progress"),
  onProgress: (handler: (p: UpdateProgress | null) => void) =>
    listen<UpdateProgress | null>("update-progress", (e) => handler(e.payload)),
};

/** Request log (model requests with their prompts and replies, no keys). */
export const logIpc = {
  get: () => invoke<LogView>("get_request_log"),
  set: (settings: LogSettings) => invoke<LogView>("set_request_log", { settings }),
  clear: () => invoke<LogView>("clear_request_log"),
  reveal: () => invoke<void>("reveal_request_log"),
};

export interface EngineEvents {
  onStates(states: SegmentState[]): void;
  onUsage(usage: SessionUsage): void;
  onNotice(message: string): void;
  onRequest(record: RequestRecord): void;
  onAssist(event: AssistEvent): void;
  onFills(fills: Fill[]): void;
  onSqueeze(event: SqueezeEvent): void;
  onProjectTranslate(view: ProjectTranslateView): void;
  /** Settings changed in another window. */
  onSettings(): void;
  /** A file the system opened went into this (empty) window. */
  onOpened(view: SessionView): void;
  /** A figure or table is back from its own window. */
  onDocked(): void;
}

export async function subscribe(handlers: EngineEvents): Promise<UnlistenFn> {
  // Events sent to this window (its document's) and to every window. A
  // plain `listen` would also hear the documents of the other windows.
  const win = getCurrentWebviewWindow();
  const unlisten = await Promise.all([
    win.listen<SegmentState[]>("segment-states", (e) => handlers.onStates(e.payload)),
    win.listen<SessionUsage>("usage", (e) => handlers.onUsage(e.payload)),
    win.listen<string>("notice", (e) => handlers.onNotice(e.payload)),
    win.listen<RequestRecord>("request-log", (e) => handlers.onRequest(e.payload)),
    win.listen<AssistEvent>("assist", (e) => handlers.onAssist(e.payload)),
    win.listen<Fill[]>("segment-fills", (e) => handlers.onFills(e.payload)),
    win.listen<SqueezeEvent>("squeeze", (e) => handlers.onSqueeze(e.payload)),
    win.listen<ProjectTranslateView>("project-translate", (e) => handlers.onProjectTranslate(e.payload)),
    win.listen<string>("settings-changed", (e) => {
      if (e.payload !== win.label) handlers.onSettings();
    }),
    win.listen<SessionView>("document-opened", (e) => handlers.onOpened(e.payload)),
    win.listen("exhibit-docked", () => handlers.onDocked()),
  ]);
  return () => unlisten.forEach((fn) => fn());
}

/** Error from a rejected `invoke` as a display string. */
export function errorMessage(err: unknown): string {
  if (typeof err === "string") return err;
  if (err instanceof Error) return err.message;
  return String(err);
}

/** The file changed on disk since it was read or saved, so the save was refused (`CommandError::ChangedOnDisk`). */
export function isChangedOnDisk(err: unknown): boolean {
  return errorMessage(err) === "changed on disk";
}

/** The PDF was built before a pairing, an unpairing or a swap without a pair (`CommandError::StalePdf`). */
export function isStalePdf(err: unknown): boolean {
  return errorMessage(err) === "stale pdf";
}
