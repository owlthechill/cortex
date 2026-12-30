<script lang="ts">
  import { app } from "../lib/store.svelte";
  import * as api from "../lib/api";
  import Icon from "./Icon.svelte";

  const SUGGESTED_TAGS = ["lecture", "exam-relevant", "needs-review", "key-concept", "worked-example", "reference"];

  // Local editable state, synced from app.metaModal when it opens
  let title = $state("");
  let tags = $state<string[]>([]);
  let tagDraft = $state("");
  // Inline picker state for subject/topic (SourceMetaModal uses mock subjects in the prototype;
  // in Svelte we just edit the modal payload if subjects were needed, but since app.metaModal
  // carries full context we track the displayed topic field)
  let topicDraft = $state("");

  // Sync local state from app.metaModal whenever it becomes non-null
  $effect(() => {
    const m = app.metaModal;
    if (m) {
      title = m.title ?? "";
      tags = Array.isArray(m.tags) ? [...m.tags] : [];
      tagDraft = "";
      topicDraft = m.topic ?? "";
    }
  });

  const type = $derived(app.metaModal?.type ?? "audio");
  const typeLabel = $derived(
    ({ pdf: "PDF", pptx: "PPTX", docx: "DOCX", web: "WEB", yt: "YT", audio: "AUDIO", image: "IMAGE" } as Record<string, string>)[type]
    ?? type.toUpperCase()
  );

  function addTag(raw?: string) {
    const t = (raw ?? tagDraft).trim().toLowerCase().replace(/\s+/g, "-");
    if (t && !tags.includes(t)) tags = [...tags, t];
    tagDraft = "";
  }

  function removeTag(t: string) {
    tags = tags.filter(x => x !== t);
  }

  function handleTagKeyDown(e: KeyboardEvent) {
    if (e.key === "Enter") { e.preventDefault(); addTag(); }
    else if (e.key === "Backspace" && !tagDraft && tags.length) removeTag(tags[tags.length - 1]);
  }

  let saving = $state(false);

  async function save() {
    if (saving) return;
    const m = app.metaModal;
    const name = title.trim();

    // No backend update_source command exists. Rather than emit a false
    // "updated" success, acknowledge and close.
    app.pushToast({
      kind: "info",
      title: "Details noted",
      body: name || "No backing source to update",
    });
    app.metaModal = null;
  }

  function close() {
    app.metaModal = null;
  }

  function onKeyDown(e: KeyboardEvent) {
    if (e.key === "Escape") close();
  }
</script>

<svelte:window onkeydown={onKeyDown} />

{#if app.metaModal !== null}
  <!-- svelte-ignore a11y_click_events_have_key_events a11y_no_static_element_interactions -->
  <div class="overlay" role="presentation" onmousedown={close}>
    <!-- svelte-ignore a11y_click_events_have_key_events a11y_no_static_element_interactions -->
    <div class="meta-modal" role="presentation" onmousedown={e => e.stopPropagation()}>
      <header class="meta-head">
        <div>
          <div class="eyebrow">Edit source</div>
          <div class="meta-title-h mono">Source details</div>
        </div>
        <button class="btn btn--icon btn--sm btn--ghost" onclick={close}>
          <Icon name="x" size={12} />
        </button>
      </header>

      <div class="meta-body">
        <!-- Title field -->
        <div class="field">
          <!-- svelte-ignore a11y_label_has_associated_control -->
          <label class="onb-label mono">SOURCE TITLE</label>
          <div class="meta-title-row">
            <span class={"badge badge--" + (type === "audio" ? "audio" : type)}>
              <span class="dot"></span>{typeLabel}
            </span>
            <!-- svelte-ignore a11y_autofocus -->
            <input
              class="input"
              autofocus
              bind:value={title}
              placeholder="Give this source a clear name…"
            />
          </div>
        </div>

        <!-- Topic field (simple input, no full picker needed without backend subjects here) -->
        <div class="meta-grid">
          <div class="field">
            <!-- svelte-ignore a11y_label_has_associated_control -->
            <label class="onb-label mono">SUBJECT</label>
            <div class="picker">
              <button type="button" class="picker-btn">
                <Icon name="diamond" size={12} color="var(--fg-faint)" />
                <span class="picker-val">{app.activeSubject?.name ?? "—"}</span>
                <Icon name="chevron" size={11} style="transform:rotate(90deg);color:var(--fg-faint)" />
              </button>
            </div>
          </div>
          <div class="field">
            <!-- svelte-ignore a11y_label_has_associated_control -->
            <label class="onb-label mono">TOPIC</label>
            <div class="picker">
              <button type="button" class="picker-btn">
                <Icon name="chevron" size={12} color="var(--fg-faint)" />
                <span class="picker-val {topicDraft ? '' : 'ph'}">{topicDraft || "Choose topic"}</span>
                <Icon name="chevron" size={11} style="transform:rotate(90deg);color:var(--fg-faint)" />
              </button>
            </div>
          </div>
        </div>

        <!-- Tags -->
        <div class="field">
          <!-- svelte-ignore a11y_label_has_associated_control -->
          <label class="onb-label mono">TAGS</label>
          <div class="tag-editor">
            {#each tags as t}
              <span class="src-tag editable">
                {t}
                <button class="tag-x" onclick={() => removeTag(t)}>
                  <Icon name="x" size={9} />
                </button>
              </span>
            {/each}
            <input
              class="tag-input mono"
              bind:value={tagDraft}
              placeholder={tags.length ? "add…" : "type a tag, press Enter…"}
              onkeydown={handleTagKeyDown}
            />
          </div>
          <div class="tag-suggest">
            {#each SUGGESTED_TAGS.filter(s => !tags.includes(s)) as s}
              <button class="tag-chip-add" onclick={() => addTag(s)}>
                <Icon name="plus" size={9} /> {s}
              </button>
            {/each}
          </div>
        </div>
      </div>

      <footer class="meta-foot">
        <button class="btn btn--ghost" onclick={close}>Cancel</button>
        <button class="btn btn--primary" onclick={save} disabled={saving}>
          <Icon name="check" size={13} /> Save changes
        </button>
      </footer>
    </div>
  </div>
{/if}
