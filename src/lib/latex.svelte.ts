// LaTeX state of the open document: the TeX toolchain, the project (root
// and files), and the last build of each PDF (English, Chinese mirror).

import { errorMessage, latexIpc } from "./ipc";
import { loadHidden, readSidebar } from "./fileTree";
import { LastRequest } from "./lastRequest";
import type { BuildView, MissingImage, PdfLang, ProjectSources, ProjectView, TexStatus } from "./types";

const LANG_KEY = "biwrite.pdf.lang";

function loadLang(): PdfLang {
  try {
    return localStorage.getItem(LANG_KEY) === "zh" ? "zh" : "en";
  } catch {
    return "en";
  }
}

/** The document a build is made of. */
export interface BuildSource {
  text: string;
  document: number;
  path: string | null;
}

export class LatexStore {
  status = $state<TexStatus | null>(null);
  project = $state<ProjectView | null>(null);
  sources = $state.raw<ProjectSources | null>(null);
  loadingProject = $state(false);
  /** Backups, drafts and `hidden` folders are left out of the project's files. */
  paperOnly = $state(readSidebar("paperOnly") !== "0");
  hidden = $state.raw<string[]>([]);
  #projectRequest = 0;
  /** Pictures the open document names that are not on disk yet, with the
   * web addresses it gives for them. */
  missingImages = $state<MissingImage[]>([]);
  builds = $state<Record<PdfLang, BuildView | null>>({ en: null, zh: null });
  building = $state<Record<PdfLang, boolean>>({ en: false, zh: false });
  /** Why a build could not run (no TeX, unsaved document), per language. */
  failure = $state<Record<PdfLang, string | null>>({ en: null, zh: null });
  /** The PDF on show. */
  lang = $state<PdfLang>(loadLang());
  /**
   * The PDF was built before a pairing, an unpairing or a swap without a
   * pair: its clicks and the cursor map nothing until it is built again.
   */
  stale = $state<Record<PdfLang, boolean>>({ en: false, zh: false });
  /** The files open when the builds on show were started. */
  readonly builtFor: Record<PdfLang, string | null> = { en: null, zh: null };
  #requests: Record<PdfLang, LastRequest> = { en: new LastRequest(), zh: new LastRequest() };
  /** Bumped by `outdate`: a build started before it is stale when it ends. */
  #context = 0;

  get ready(): boolean {
    return !!this.status?.found;
  }

  setLang(lang: PdfLang): void {
    this.lang = lang;
    try {
      localStorage.setItem(LANG_KEY, lang);
    } catch {
      // Not persisted; harmless.
    }
  }

  async loadStatus(refresh = false): Promise<void> {
    try {
      this.status = await latexIpc.status(refresh);
    } catch (err) {
      this.failure.en = errorMessage(err);
    }
  }

  /** The open document changed: its project, and builds of another project dropped. */
  /** Read the project of the open document. With `moved` it was saved elsewhere, so the builds are the old file's. */
  async loadProject(moved = false): Promise<void> {
    const request = ++this.#projectRequest;
    this.loadingProject = true;
    let next: ProjectView | null = null;
    try {
      next = await latexIpc.project();
    } catch {
      next = null;
    }
    if (request !== this.#projectRequest) return;
    this.loadingProject = false;
    const before = this.project;
    this.project = next;
    if (next && next.folder !== before?.folder) this.hidden = loadHidden(next.folder);
    if (moved || !next || !before || before.folder !== next.folder || before.root !== next.root) {
      // A build under way is of the project before.
      this.cancel("en");
      this.cancel("zh");
      this.sources = null;
      this.builds = { en: null, zh: null };
      this.failure = { en: null, zh: null };
      this.stale = { en: false, zh: false };
    }
  }

  /** What the PDFs are built from changed (a pairing, an unpairing, a swap without a pair). */
  outdate(): void {
    this.#context++;
    this.stale = { en: this.builds.en !== null, zh: this.builds.zh !== null };
  }

  /** The backend found the PDF of `lang` stale. */
  markStale(lang: PdfLang): void {
    if (this.builds[lang]) this.stale[lang] = true;
  }

  /**
   * Build one PDF from what `source` gives when its turn comes (`null`:
   * nothing to build any more). Asked for while one of this language runs,
   * it is built again once that ends. `done` gets the finished build.
   */
  compile(
    lang: PdfLang,
    source: () => Promise<BuildSource | null>,
    done: (build: BuildView) => void = () => {},
  ): Promise<void> {
    return this.#requests[lang].run(async (current) => {
      this.building[lang] = true;
      this.failure[lang] = null;
      try {
        const from = await source();
        if (!from || !current()) return;
        const context = this.#context;
        const build = await latexIpc.compile(lang, from.text, from.document);
        if (!current()) return;
        this.builds[lang] = build;
        this.builtFor[lang] = from.path;
        this.stale[lang] = context !== this.#context;
        done(build);
      } catch (err) {
        const message = errorMessage(err);
        if (message !== "cancelled" && current()) this.failure[lang] = message;
      } finally {
        if (current()) this.building[lang] = false;
      }
    });
  }

  /** Ends with the build of `lang` that runs, and the one waiting for it. */
  ended(lang: PdfLang): Promise<void> {
    return this.#requests[lang].ended;
  }

  cancel(lang: PdfLang): void {
    if (!this.building[lang]) return;
    this.#requests[lang].stop();
    this.building[lang] = false;
    latexIpc.cancel(lang).catch(() => {});
  }
}
