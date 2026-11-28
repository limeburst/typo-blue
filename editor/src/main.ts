// The post editor: TipTap on the page the server renders, saving through
// the blog's JSON endpoints. Drafts save themselves two seconds after the
// last edit; a published post saves only when asked, and leaving with
// unsaved changes asks first.

import { Editor } from "@tiptap/core";
import StarterKit from "@tiptap/starter-kit";
import Typography from "@tiptap/extension-typography";
import Link from "@tiptap/extension-link";
import Image from "@tiptap/extension-image";
import { Placeholder } from "@tiptap/extensions";
import { isHeic, shrinkImage } from "./shrink-image";
import { stripImageMetadata } from "./strip-image-metadata";

type EditorData = {
  slug: string;
  post_id: string | null;
  title: string;
  content: string;
  published: string | null;
  published_label: string | null;
  email_sent: boolean;
};

type UploadedImage = {
  id: string;
  url: string;
  filename: string;
  key: string;
};

const AUTOSAVE_DELAY = 2000;

function element<T extends HTMLElement>(id: string): T {
  const found = document.getElementById(id);
  if (!found) throw new Error(`#${id} is missing`);
  return found as T;
}

async function request<T>(url: string, method: string, body?: unknown): Promise<T> {
  const response = await fetch(url, {
    method,
    headers: body === undefined ? {} : { "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const data = await response.json().catch(() => ({}));
  if (!response.ok) {
    throw new Error(data.error ?? `${response.status}`);
  }
  return data as T;
}

function seoulTime(date: Date): string {
  return new Intl.DateTimeFormat("ko-KR", {
    timeZone: "Asia/Seoul",
    hour: "2-digit",
    minute: "2-digit",
    hourCycle: "h23",
  }).format(date);
}

function wordCount(html: string): number {
  const text = new DOMParser().parseFromString(html, "text/html").body.textContent ?? "";
  return text.split(/\s+/).filter((word) => word.length > 0).length;
}

function main() {
  const data: EditorData = JSON.parse(element("editor-data").textContent ?? "{}");
  const base = `/@${data.slug}/posts`;

  const titleInput = element<HTMLInputElement>("editor-title");
  const statusLine = element("editor-status");
  const autosaveLine = element("autosave-status");
  const messageLine = element("editor-message");
  const saveButton = element<HTMLButtonElement>("save-button");
  const publishButton = element<HTMLButtonElement>("publish-button");
  const unpublishButton = element<HTMLButtonElement>("unpublish-button");
  const emailButton = element<HTMLButtonElement>("email-button");
  const deleteButton = element<HTMLButtonElement>("delete-button");
  const fileInput = element<HTMLInputElement>("image-upload");
  const uploadButton = element<HTMLButtonElement>("image-upload-button");
  const thumbnails = element("thumbnails");

  let postId = data.post_id;
  let published = data.published !== null;
  let publishedLabel = data.published_label;
  let emailSent = data.email_sent;
  let savedTitle = data.title;
  let savedContent = data.content;
  let savedAt: Date | null = null;
  let deleted = false;
  let busy = false;
  let images: UploadedImage[] = [];

  const editor = new Editor({
    element: element("editor-content"),
    content: data.content,
    extensions: [
      StarterKit.configure({ link: false }),
      Typography,
      // Not opened while editing.
      Link.configure({ openOnClick: false }),
      Image.configure({ inline: true, allowBase64: false }),
      Placeholder.configure({ placeholder: "내용" }),
    ],
    onUpdate: () => {
      render();
      scheduleAutosave();
    },
    onSelectionUpdate: () => renderToolbar(),
    onTransaction: () => renderToolbar(),
  });

  const content = () => editor.getHTML();
  const isEmpty = () => editor.isEmpty;

  let messageTimer: number | undefined;
  function say(text: string, error = false) {
    messageLine.textContent = text;
    messageLine.classList.toggle("error", error);
    messageLine.hidden = false;
    clearTimeout(messageTimer);
    messageTimer = window.setTimeout(() => (messageLine.hidden = true), error ? 6000 : 4000);
  }

  // Saves run one after another, so that an autosave and a save in flight
  // at once do not both create a post.
  let queue: Promise<unknown> = Promise.resolve();
  function enqueue<T>(work: () => Promise<T>): Promise<T> {
    const next = queue.then(work, work);
    queue = next.catch(() => {});
    return next;
  }

  function markSaved(id: string, title: string, html: string) {
    if (postId === null) {
      // So that reloading opens the post rather than a new one.
      history.replaceState(null, "", `${base}/${id}/edit`);
    }
    postId = id;
    savedTitle = title;
    savedContent = html;
    savedAt = new Date();
  }

  const commands: Record<string, () => void> = {
    h1: () => editor.chain().focus().toggleHeading({ level: 1 }).run(),
    h2: () => editor.chain().focus().toggleHeading({ level: 2 }).run(),
    h3: () => editor.chain().focus().toggleHeading({ level: 3 }).run(),
    bold: () => editor.chain().focus().toggleBold().run(),
    italic: () => editor.chain().focus().toggleItalic().run(),
    bulletList: () => editor.chain().focus().toggleBulletList().run(),
    orderedList: () => editor.chain().focus().toggleOrderedList().run(),
    link: () => {
      const previous = editor.getAttributes("link").href as string | undefined;
      const url = window.prompt("URL", previous ?? "");
      if (url === null) return;
      if (url === "") {
        editor.chain().focus().extendMarkRange("link").unsetLink().run();
        return;
      }
      editor.chain().focus().extendMarkRange("link").setLink({ href: url }).run();
    },
    unlink: () => editor.chain().focus().unsetLink().run(),
  };

  const activeWhen: Record<string, () => boolean> = {
    h1: () => editor.isActive("heading", { level: 1 }),
    h2: () => editor.isActive("heading", { level: 2 }),
    h3: () => editor.isActive("heading", { level: 3 }),
    bold: () => editor.isActive("bold"),
    italic: () => editor.isActive("italic"),
    bulletList: () => editor.isActive("bulletList"),
    orderedList: () => editor.isActive("orderedList"),
    link: () => editor.isActive("link"),
  };

  const toolbarButtons = Array.from(document.querySelectorAll<HTMLButtonElement>("[data-command]"));
  for (const button of toolbarButtons) {
    button.addEventListener("click", () => commands[button.dataset.command!]?.());
  }

  function renderToolbar() {
    for (const button of toolbarButtons) {
      const command = button.dataset.command!;
      const active = activeWhen[command]?.() ?? false;
      button.classList.toggle("active", active);
      if (command in activeWhen) button.setAttribute("aria-pressed", String(active));
      if (command === "unlink") button.disabled = !editor.isActive("link");
    }
  }

  function render() {
    const words = wordCount(content());
    const minutes = Math.ceil(words / 200);
    const parts = [
      published ? `발행됨 ${publishedLabel ?? ""}`.trim() : "초안",
      emailSent && "이메일 발송됨",
      `${words}단어`,
      minutes > 0 && `${minutes}분`,
      postId && savedAt && `마지막 저장 ${seoulTime(savedAt)}`,
    ].filter(Boolean);
    statusLine.textContent = parts.join(" · ");

    publishButton.hidden = published;
    unpublishButton.hidden = !published;
    emailButton.hidden = !(published && postId);
    emailButton.textContent = emailSent ? "이메일 발송 완료" : "이메일 발송";
    emailButton.disabled = busy || emailSent;
    deleteButton.hidden = postId === null;
    for (const button of [saveButton, publishButton, unpublishButton, deleteButton]) {
      button.disabled = busy;
    }
    if (published) autosaveLine.textContent = "";
  }

  // Drafts save themselves, published posts never do.
  let autosaveTimer: number | undefined;
  let fadeTimer: number | undefined;
  function scheduleAutosave() {
    clearTimeout(autosaveTimer);
    if (published) return;
    autosaveTimer = window.setTimeout(autosave, AUTOSAVE_DELAY);
  }

  function showAutosave(text: string, fadeAfter?: number, error = false) {
    clearTimeout(fadeTimer);
    autosaveLine.textContent = ` · ${text}`;
    autosaveLine.classList.toggle("red", error);
    autosaveLine.style.opacity = "1";
    if (fadeAfter) fadeTimer = window.setTimeout(() => (autosaveLine.style.opacity = "0"), fadeAfter);
  }

  function changed() {
    return titleInput.value !== savedTitle || content() !== savedContent;
  }

  async function autosave() {
    if (published || deleted || !changed()) return;
    if (!titleInput.value.trim() && isEmpty()) return;
    showAutosave("자동저장 중...");
    try {
      await enqueue(async () => {
        if (published || deleted) return;
        const title = titleInput.value;
        const html = content();
        const result = await request<{ post_id: string }>(`${base}/autosave`, "POST", {
          post_id: postId,
          title,
          content: html,
        });
        markSaved(result.post_id, title, html);
      });
      showAutosave("자동저장됨", 2000);
    } catch (error) {
      console.error("Autosave failed:", error);
      showAutosave("자동저장 실패", 4000, true);
    }
    render();
  }

  // Images belong to a post, so a new one is saved as a draft first.
  async function ensurePostId(): Promise<string> {
    if (postId) return postId;
    await enqueue(async () => {
      if (postId) return;
      const title = titleInput.value;
      const html = content();
      const result = await request<{ post_id: string }>(`${base}/autosave`, "POST", {
        post_id: null,
        title,
        content: html,
      });
      markSaved(result.post_id, title, html);
    });
    render();
    return postId!;
  }

  async function save(publish: boolean) {
    busy = true;
    render();
    clearTimeout(autosaveTimer);
    try {
      await enqueue(async () => {
        const title = titleInput.value;
        const html = content();
        const result = await request<{
          post_id: string;
          published: string | null;
          published_label: string | null;
          message: string;
        }>(`${base}/save`, "POST", {
          post_id: postId,
          title,
          content: html,
          publish: publish || published,
        });
        markSaved(result.post_id, title, html);
        published = result.published !== null;
        publishedLabel = result.published_label;
        autosaveLine.textContent = "";
        say(result.message);
      });
    } catch (error) {
      console.error("Save failed:", error);
      say(error instanceof Error && error.message ? `❗️ ${error.message}` : "❗️", true);
    } finally {
      busy = false;
      render();
    }
  }

  saveButton.addEventListener("click", () => save(false));
  publishButton.addEventListener("click", () => save(true));

  unpublishButton.addEventListener("click", async () => {
    if (!postId) return;
    busy = true;
    render();
    try {
      const result = await enqueue(() =>
        request<{ message: string }>(`${base}/${postId}/unpublish`, "POST"),
      );
      published = false;
      publishedLabel = null;
      say(result.message);
    } catch (error) {
      console.error("Unpublish failed:", error);
      say("❗️", true);
    } finally {
      busy = false;
      render();
    }
  });

  deleteButton.addEventListener("click", async () => {
    if (!postId) return;
    if (!window.confirm("정말로 이 글을 삭제하시겠습니까? 이 작업은 되돌릴 수 없습니다.")) return;
    busy = true;
    render();
    try {
      const result = await enqueue(() =>
        request<{ message: string; redirect: string }>(`${base}/${postId}/delete`, "POST"),
      );
      deleted = true;
      say(result.message);
      window.location.href = result.redirect;
    } catch (error) {
      console.error("Delete failed:", error);
      say("삭제에 실패했습니다.", true);
      busy = false;
      render();
    }
  });

  emailButton.addEventListener("click", async () => {
    if (!postId) {
      say("글을 먼저 발행해야 합니다.");
      return;
    }
    busy = true;
    render();
    try {
      await request<{ message: string }>(`${base}/${postId}/email`, "POST");
      emailSent = true;
      say("이메일이 성공적으로 발송되었습니다! ✅");
    } catch (error) {
      say(error instanceof Error && error.message ? error.message : "이메일 발송 중 오류가 발생했습니다.", true);
    } finally {
      busy = false;
      render();
    }
  });

  function renderThumbnails() {
    thumbnails.replaceChildren(
      ...images.map((image) => {
        const box = document.createElement("div");
        box.className = "thumbnail";
        const img = document.createElement("img");
        img.src = image.url;
        img.alt = image.filename;
        img.title = "본문에 넣기";
        img.addEventListener("click", () => {
          editor.chain().focus().setImage({ src: image.url, alt: image.filename }).run();
        });
        const remove = document.createElement("button");
        remove.type = "button";
        remove.textContent = "삭제";
        remove.setAttribute("aria-label", `${image.filename} 삭제`);
        remove.addEventListener("click", () => deleteImage(image));
        box.append(img, remove);
        return box;
      }),
    );
  }

  async function loadImages() {
    if (!postId) return;
    try {
      images = await request<UploadedImage[]>(`/api/images?postId=${encodeURIComponent(postId)}`, "GET");
      renderThumbnails();
    } catch (error) {
      console.error("Failed to load images:", error);
    }
  }

  async function deleteImage(image: UploadedImage) {
    if (content().includes(image.key)) {
      say("본문에 들어 있는 이미지입니다. 본문에서 먼저 지워 주세요.", true);
      return;
    }
    if (!window.confirm("이미지를 삭제할까요?")) return;
    try {
      await request(`/api/images/${image.id}`, "DELETE");
      images = images.filter((other) => other.id !== image.id);
      renderThumbnails();
      say("이미지가 삭제되었습니다.");
    } catch (error) {
      say(error instanceof Error && error.message ? error.message : "이미지 삭제에 실패했습니다.", true);
    }
  }

  async function dimensions(blob: Blob): Promise<{ width: number; height: number }> {
    const url = URL.createObjectURL(blob);
    try {
      return await new Promise((resolve, reject) => {
        const img = new window.Image();
        img.onload = () => resolve({ width: img.naturalWidth, height: img.naturalHeight });
        img.onerror = () => reject(new Error("Failed to load image"));
        img.src = url;
      });
    } finally {
      URL.revokeObjectURL(url);
    }
  }

  async function upload(file: File, forPost: string): Promise<UploadedImage> {
    // Shrink a large photo, and drop the EXIF (location, camera) of one kept
    // as it is.
    const shrunk = await shrinkImage(file);
    if (isHeic(shrunk)) {
      throw new Error(
        `${file.name}: 이 브라우저는 HEIC 사진을 변환할 수 없습니다. Safari에서 올리거나 JPEG로 바꿔 올려 주세요.`,
      );
    }
    const body = await stripImageMetadata(shrunk);
    const { width, height } = await dimensions(body);
    const { presignedUrl, imageId } = await request<{ presignedUrl: string; imageId: string }>(
      "/api/images/upload-url",
      "POST",
      { postId: forPost, filename: shrunk.name, width, height, contentType: shrunk.type, size: body.size },
    );
    // The link is signed for this type and size, and for If-None-Match.
    const put = await fetch(presignedUrl, {
      method: "PUT",
      headers: { "Content-Type": shrunk.type, "If-None-Match": "*" },
      body,
    });
    if (!put.ok) throw new Error("R2 업로드 실패");
    return request<UploadedImage>("/api/images/confirm", "POST", { imageId, postId: forPost });
  }

  uploadButton.addEventListener("click", () => fileInput.click());
  fileInput.addEventListener("change", async () => {
    const files = Array.from(fileInput.files ?? []);
    if (files.length === 0) return;
    uploadButton.disabled = true;
    uploadButton.textContent = "업로드 중...";
    try {
      let forPost: string;
      try {
        forPost = await ensurePostId();
      } catch (error) {
        console.error("Failed to save the post before uploading:", error);
        say("글 저장에 실패했습니다.", true);
        return;
      }
      const results = await Promise.allSettled(files.map((file) => upload(file, forPost)));
      const uploaded = results.flatMap((result) => (result.status === "fulfilled" ? [result.value] : []));
      const failures = results.flatMap((result) => (result.status === "rejected" ? [result.reason] : []));
      images.push(...uploaded);
      renderThumbnails();
      for (const image of uploaded) {
        editor.chain().focus().setImage({ src: image.url, alt: image.filename }).run();
      }
      if (failures.length === 0) {
        say(`이미지 ${uploaded.length}개가 업로드되었습니다.`);
      } else if (uploaded.length > 0) {
        say(`${uploaded.length}개 업로드 성공, ${failures.length}개 실패`, true);
      } else {
        const reason = failures[0];
        say(reason instanceof Error && reason.message ? reason.message : "이미지 업로드에 실패했습니다.", true);
      }
    } finally {
      uploadButton.disabled = false;
      uploadButton.textContent = "이미지 업로드";
      fileInput.value = "";
    }
  });

  titleInput.addEventListener("input", () => {
    render();
    scheduleAutosave();
  });

  // Published posts are not autosaved, so this is all that keeps their
  // edits from being lost.
  window.addEventListener("beforeunload", (event) => {
    if (!deleted && (titleInput.value.trim() || !isEmpty()) && changed()) {
      event.preventDefault();
    }
  });

  // What TipTap made of the stored HTML is what counts as saved.
  savedContent = content();
  render();
  renderToolbar();
  loadImages();
}

main();
