<script lang="ts">
  // Subject detail panel (modal). Opened by clicking the subject header in
  // SubjectView. Holds calendar matching, topics and the module framework — whose
  // original file opens in-app as a PDF, like a source.
  import { app } from "../lib/store.svelte";
  import * as api from "../lib/api";
  import Icon from "./Icon.svelte";
  import TopicRow from "./TopicRow.svelte";
  import { convertFileSrc } from "@tauri-apps/api/core";

  const subj = $derived(app.activeSubject);

  // ── Module framework ──────────────────────────────────────────
  let framework = $state<api.FrameworkMeta | null>(null);
  let fwBusy = $state(false);
  // Document viewer overlay state.
  let fwViewing = $state(false);
  let fwText = $state<string | null>(null);
  const fwSrc = $derived(framework?.file_path ? convertFileSrc(framework.file_path) : "");

  async function loadFramework() {
    const id = subj?.id;
    if (!id) { framework = null; return; }
    framework = await api.getSubjectFramework(id).catch(() => null);
  }
  async function uploadFramework() {
    if (!subj) return;
    try {
      const { open } = await import("@tauri-apps/plugin-dialog");
      const picked = await open({
        multiple: false,
        directory: false,
        filters: [{ name: "Documents", extensions: ["pdf", "epub", "docx", "pptx", "doc", "ppt", "txt", "md", "png", "jpg", "jpeg"] }],
      });
      const path = typeof picked === "string" ? picked : picked?.[0] ?? null;
      if (!path) return;
      fwBusy = true;
      framework = await api.setSubjectFramework(subj.id, path);
      app.pushToast({ kind: "success", title: "Module framework saved", body: framework.filename });
    } catch (e) {
      app.pushToast({ kind: "error", title: "Could not read framework", body: String(e) });
    } finally {
      fwBusy = false;
    }
  }
  async function removeFramework() {
    if (!subj) return;
    if (!(await app.confirm({ title: "Remove module framework?", okLabel: "Remove", danger: true }))) return;
    try {
      await api.clearSubjectFramework(subj.id);
      framework = null;
    } catch (e) {
      app.pushToast({ kind: "error", title: "Remove failed", body: String(e) });
    }
  }
  async function viewFramework() {
    if (!subj || !framework) return;
    fwText = null;
    if (framework.view_kind === "text" || !framework.file_path) {
      fwText = (await api.getSubjectFrameworkText(subj.id).catch(() => null)) ?? "";
    }
    fwViewing = true;
  }

  async function addTopic() {
    const name = await app.prompt({ title: "Add topic", label: "Topic name", placeholder: "e.g. Determinism" });
    if (name) await app.createTopic(name);
  }

  // Calendar match keywords (no AI): comma-separated terms that appear in this
  // subject's timetable events, so lectures auto-file to it.
  let aliasInput = $state("");
  $effect(() => { aliasInput = subj?.calendar_aliases ?? ""; });
  async function saveAliases() {
    if (!subj || aliasInput === (subj.calendar_aliases ?? "")) return;
    try {
      const n = await api.setSubjectAliases(subj.id, aliasInput);
      await app.refresh();
      app.notifyEventsChanged();
      if (n > 0) app.pushToast({ kind: "success", title: `Filed ${n} calendar event${n === 1 ? "" : "s"}` });
    } catch (e) {
      app.pushToast({ kind: "error", title: "Couldn't save keywords", body: String(e) });
    }
  }

  function editSubject() {
    if (!subj) return;
    app.openEdit({
      kind: "subject",
      id: subj.id,
      name: subj.name,
      code: subj.code ?? "",
      glyph: subj.glyph,
      color: app.subjectColor(subj),
    });
  }

  // Load the framework whenever the panel opens (or the subject changes).
  $effect(() => {
    if (!app.subjectPanelOpen) { fwViewing = false; return; }
    void subj?.id;
    loadFramework();
  });

  function onKey(e: KeyboardEvent) {
    if (!app.subjectPanelOpen) return;
    e.stopPropagation();
    if (e.key === "Escape") {
      e.preventDefault();
      if (fwViewing) fwViewing = false;
      else app.closeSubjectPanel();
    }
  }

  // ── formatting helpers ────────────────────────────────────────
  function fmtMs(ms: number): string {
    if (!ms) return "—";
    try {
      return new Date(ms).toLocaleDateString(undefined, { day: "numeric", month: "short", year: "numeric" });
    } catch {
      return "—";
    }
  }
</script>

<svelte:window onkeydown={onKey} />

{#if app.subjectPanelOpen && subj}
  <div class="sp-back" role="presentation" onmousedown={() => app.closeSubjectPanel()}>
    <div class="sp" role="dialog" aria-modal="true" tabindex="-1" onmousedown={(e) => e.stopPropagation()}>
      <!-- Header -->
      <div class="sp-head">
        <span class="sp-glyph" style="color:{app.subjectColor(subj)}">{subj.glyph || "◆"}</span>
        <div class="sp-titles">
          <div class="sp-name">{subj.name}</div>
          <div class="sp-sub mono">
            {subj.code ? subj.code + " · " : ""}{subj.sourceCount}
            {subj.sourceCount === 1 ? "source" : "sources"} · {subj.topics.length}
            {subj.topics.length === 1 ? "topic" : "topics"}
          </div>
        </div>
        <button class="btn btn--sm btn--ghost" onclick={editSubject}><Icon name="pencil" size={12} /> Edit</button>
        <button class="btn btn--icon btn--sm btn--ghost" title="Close" onclick={() => app.closeSubjectPanel()}>
          <Icon name="x" size={14} />
        </button>
      </div>

      <div class="sp-body">
        <!-- Calendar matching -->
        <section class="sp-card">
          <div class="sp-card-h"><Icon name="calendar" size={14} /><span>Calendar matching</span></div>
          <input class="input mono" placeholder="keywords, e.g. GenLing, GL178" bind:value={aliasInput} onblur={saveAliases} />
          <p class="sp-faint sm" style="margin:8px 0 0">Comma-separated terms that appear in your timetable events for this subject — lectures with these in the title auto-file here (no AI). Saved on blur; re-files your calendar instantly.</p>
        </section>

        <!-- Topics -->
        <section class="sp-card">
          <div class="sp-card-h">
            <Icon name="grid" size={14} /><span>Topics</span>
            <div class="grow"></div>
            <button class="btn btn--sm btn--ghost" onclick={addTopic}><Icon name="plus" size={12} /> Add topic</button>
          </div>
          {#if subj.topics.length === 0}
            <p class="sp-faint sm">No topics yet. Add one to group sources, cheatsheets and chats.</p>
          {:else}
            <div class="sp-topics">
              {#each subj.topics as t (t.id)}
                <TopicRow topic={t} subjectId={subj.id} />
              {/each}
            </div>
          {/if}
        </section>

        <!-- Module framework -->
        <section class="sp-card">
          <div class="sp-card-h">
            <Icon name="doc" size={14} /><span>Module framework</span>
            <div class="grow"></div>
            {#if framework}
              <button class="btn btn--sm btn--ghost" onclick={uploadFramework} disabled={fwBusy}><Icon name="upload" size={12} /> Replace</button>
              <button class="btn btn--sm btn--ghost" onclick={removeFramework}><Icon name="x" size={12} /> Remove</button>
            {/if}
          </div>
          {#if framework}
            <!-- svelte-ignore a11y_click_events_have_key_events a11y_no_static_element_interactions -->
            <div class="sp-fw" role="button" tabindex="0" title="Open framework" onclick={viewFramework}
                 onkeydown={(e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); viewFramework(); } }}>
              <Icon name="doc" size={14} />
              <span class="mono sp-fw-name">{framework.filename}</span>
              <span class="sp-faint mono sm">· {fmtMs(framework.updated_at)}</span>
              <div class="grow"></div>
              <span class="sp-open mono sm"><Icon name="external" size={11} /> view</span>
            </div>
            <p class="sp-faint sm">Chat uses this for mark/weighting questions — e.g. <em>"what is my A2 weighted?"</em>. Ignored in normal chat.</p>
          {:else}
            <div class="sp-empty">
              <p class="sp-faint">Upload your module framework (course outline with assessment weights). Chat references it only when you explicitly ask about marks or weighting.</p>
              <button class="btn btn--sm btn--primary" onclick={uploadFramework} disabled={fwBusy}>
                <Icon name="upload" size={12} /> {fwBusy ? "Reading…" : "Upload framework"}
              </button>
            </div>
          {/if}
        </section>
      </div>
    </div>

    <!-- Framework document viewer (PDF / image / text) -->
    {#if fwViewing && framework}
      <div class="fw-back" role="presentation" onmousedown={(e) => { e.stopPropagation(); fwViewing = false; }}>
        <div class="fw-view" role="dialog" aria-modal="true" tabindex="-1" onmousedown={(e) => e.stopPropagation()}>
          <div class="fw-view-h">
            <Icon name="doc" size={13} />
            <span class="mono">{framework.filename}</span>
            <div class="grow"></div>
            <button class="btn btn--icon btn--sm btn--ghost" title="Close" onclick={() => (fwViewing = false)}>
              <Icon name="x" size={14} />
            </button>
          </div>
          {#if framework.view_kind === "pdf" && fwSrc}
            <iframe class="fw-frame" src={fwSrc} title={framework.filename}></iframe>
          {:else if framework.view_kind === "image" && fwSrc}
            <div class="fw-img-wrap"><img class="fw-img" src={fwSrc} alt={framework.filename} /></div>
          {:else}
            <pre class="fw-text">{fwText ?? "Loading…"}</pre>
          {/if}
        </div>
      </div>
    {/if}
  </div>
{/if}

<style>
  .sp-back {
    /* Below the shared EditModal/confirm Dialog (z-index 200) so editing or
       deleting a subject/topic from here surfaces ABOVE the panel, not under it. */
    position: fixed; inset: 0; z-index: 150;
    display: flex; align-items: center; justify-content: center;
    background: color-mix(in oklab, var(--bg) 62%, transparent);
    backdrop-filter: blur(3px); animation: sp-fade 0.12s ease;
  }
  .sp {
    width: min(760px, calc(100vw - 48px)); max-height: calc(100vh - 64px);
    display: flex; flex-direction: column;
    background: var(--surface); border: 1px solid var(--border-strong);
    border-radius: var(--r-lg, 12px); box-shadow: 0 18px 50px rgba(0,0,0,0.5);
    animation: sp-pop 0.13s ease;
  }
  .sp-head { display: flex; align-items: center; gap: 12px; padding: 16px 18px; border-bottom: 1px solid var(--border); }
  .sp-glyph { font-size: 24px; line-height: 1; }
  .sp-titles { min-width: 0; flex: 1; }
  .sp-name { font-size: var(--r-lg, 18px); color: var(--fg-bright); font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .sp-sub { color: var(--fg-faint); font-size: 12px; margin-top: 2px; }
  .sp-body { overflow-y: auto; padding: 16px 18px 22px; display: flex; flex-direction: column; gap: 14px; }

  .sp-card { background: var(--surface-2); border: 1px solid var(--border); border-radius: var(--rad-3, 8px); padding: 14px 16px; }
  .sp-card-h { display: flex; align-items: center; gap: 8px; font-weight: 500; color: var(--fg-bright); margin-bottom: 10px; }
  .grow { flex: 1; }
  .sp-faint { color: var(--fg-faint); }
  .sm { font-size: 12px; }

  .sp-empty { display: flex; flex-direction: column; gap: 10px; align-items: flex-start; }
  .sp-empty p { margin: 0; }




  .sp-topics { display: flex; flex-direction: column; gap: 8px; }

  .sp-fw { display: flex; align-items: center; gap: 8px; padding: 10px 12px; border: 1px solid var(--border); border-radius: var(--rad-2, 6px); background: var(--surface); cursor: pointer; transition: border-color 0.12s, background 0.12s; }
  .sp-fw:hover { border-color: var(--border-strong); background: var(--surface-3, var(--surface-2)); }
  .sp-fw-name { color: var(--fg-bright); font-size: 13px; }
  .sp-open { color: var(--accent); display: inline-flex; align-items: center; gap: 4px; }

  /* Document viewer overlay */
  .fw-back { position: fixed; inset: 0; z-index: 210; display: flex; align-items: center; justify-content: center; background: color-mix(in oklab, var(--bg) 75%, transparent); backdrop-filter: blur(4px); animation: sp-fade 0.12s ease; }
  .fw-view { width: min(1100px, calc(100vw - 48px)); height: calc(100vh - 56px); display: flex; flex-direction: column; background: var(--surface); border: 1px solid var(--border-strong); border-radius: var(--r-lg, 12px); box-shadow: 0 18px 50px rgba(0,0,0,0.55); overflow: hidden; }
  .fw-view-h { display: flex; align-items: center; gap: 8px; padding: 10px 14px; border-bottom: 1px solid var(--border); color: var(--fg-bright); }
  .fw-frame { flex: 1; width: 100%; border: 0; background: #fff; }
  .fw-img-wrap { flex: 1; overflow: auto; display: flex; align-items: flex-start; justify-content: center; padding: 16px; }
  .fw-img { max-width: 100%; height: auto; }
  .fw-text { flex: 1; margin: 0; overflow: auto; padding: 18px 22px; white-space: pre-wrap; word-break: break-word; font-family: var(--font-mono); font-size: 12.5px; line-height: 1.6; color: var(--fg); }

  @keyframes sp-fade { from { opacity: 0; } to { opacity: 1; } }
  @keyframes sp-pop { from { opacity: 0; transform: translateY(6px) scale(0.98); } to { opacity: 1; transform: none; } }
</style>
