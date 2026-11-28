// What every page does in the browser: the theme switch, asking before
// what cannot be undone, copying, and counting a visit to a blog.
(() => {
  "use strict";

  const themes = [
    ["system", "시스템"],
    ["light", "밝게"],
    ["dark", "어둡게"],
  ];

  function savedTheme() {
    try {
      const theme = localStorage.getItem("theme");
      return themes.some(([value]) => value === theme) ? theme : "system";
    } catch {
      return "system";
    }
  }

  function applyTheme(theme) {
    const root = document.documentElement;
    if (theme === "system") delete root.dataset.theme;
    else root.dataset.theme = theme;
    for (const button of document.querySelectorAll("[data-theme-toggle]")) {
      const index = themes.findIndex(([value]) => value === theme);
      const next = themes[(index + 1) % themes.length];
      button.textContent = `테마: ${themes[index][1]}`;
      button.setAttribute(
        "aria-label",
        `화면 테마: ${themes[index][1]}. 누르면 ${next[1]}(으)로 바뀝니다.`
      );
    }
  }

  document.addEventListener("click", (event) => {
    const toggle = event.target.closest("[data-theme-toggle]");
    if (toggle) {
      const index = themes.findIndex(([value]) => value === savedTheme());
      const next = themes[(index + 1) % themes.length][0];
      try {
        localStorage.setItem("theme", next);
      } catch {
        // The theme lasts for this page only.
      }
      applyTheme(next);
      return;
    }

    const copy = event.target.closest("[data-copy]");
    if (copy) {
      navigator.clipboard?.writeText(copy.dataset.copy).then(() => {
        const label = copy.textContent;
        copy.textContent = "복사됨";
        setTimeout(() => (copy.textContent = label), 1500);
      });
      return;
    }

    const opener = event.target.closest("[data-open-dialog]");
    if (opener) {
      document.getElementById(opener.dataset.openDialog)?.showModal();
      return;
    }

    const closer = event.target.closest("[data-close-dialog]");
    if (closer) {
      closer.closest("dialog")?.close();
    }
  });

  // Forms that delete or disconnect ask first.
  document.addEventListener("submit", (event) => {
    const form = event.target;
    const message = form.dataset.confirm;
    if (message && !window.confirm(message)) {
      event.preventDefault();
      return;
    }
    // Once is enough.
    for (const button of form.querySelectorAll("button[type=submit], button:not([type])")) {
      setTimeout(() => (button.disabled = true));
    }
  });

  // A field that must match a value, such as a blog's ID before deleting
  // it, enables its form's button once it does.
  document.addEventListener("input", (event) => {
    const field = event.target.closest("[data-must-equal]");
    if (!field) return;
    const button = field.form?.querySelector("button[type=submit]");
    if (button) button.disabled = field.value !== field.dataset.mustEqual;
  });

  function trackPageView() {
    const tracker = document.querySelector("[data-track-blog]");
    if (!tracker) return;
    setTimeout(() => {
      fetch("/api/track-page-view", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          blogId: tracker.dataset.trackBlog,
          postId: tracker.dataset.trackPost || null,
          userAgent: navigator.userAgent,
          referrer: document.referrer || null,
          path: location.pathname,
        }),
      }).catch(() => {});
    }, 1000);
  }

  document.addEventListener("DOMContentLoaded", () => {
    applyTheme(savedTheme());
    trackPageView();
  });
})();
