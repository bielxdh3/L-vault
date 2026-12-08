(() => {
  "use strict";

  const MAX_RENDERED_PAGES = 3;
  const PAGE_GAP = 14;

  function showPreviewFallback(image) {
    if (!(image instanceof HTMLImageElement)) return;
    image.hidden = true;
    const fallback = image.parentElement?.querySelector(".preview-fallback");
    if (fallback instanceof HTMLElement) fallback.hidden = false;
  }

  function wirePreviewImages(container) {
    container.querySelectorAll("[data-preview-image]").forEach((image) => {
      image.addEventListener("error", () => showPreviewFallback(image), { once: true });
      if (image.complete && image.naturalWidth === 0) showPreviewFallback(image);
    });
  }

  const gallery = document.querySelector("[data-gallery-browser]");
  const galleryPages = gallery?.querySelector("[data-gallery-pages]");
  const previousWrap = gallery?.querySelector("[data-gallery-previous-wrap]");
  const nextWrap = gallery?.querySelector("[data-gallery-next-wrap]");
  const previousLink = previousWrap?.querySelector("[data-gallery-load-previous]");
  const nextLink = nextWrap?.querySelector("[data-gallery-load-next]");
  const status = gallery?.querySelector("[data-gallery-status]");
  const pageNavigation = gallery?.parentElement?.querySelector("[data-gallery-page-navigation]");
  const pageLabel = pageNavigation?.querySelector("[data-gallery-page-label]");
  const pagePreviousLink = pageNavigation?.querySelector("[data-gallery-page-previous]");
  const pageNextLink = pageNavigation?.querySelector("[data-gallery-page-next]");
  const beforeSpacer = gallery?.querySelector('[data-gallery-spacer="before"]');
  const afterSpacer = gallery?.querySelector('[data-gallery-spacer="after"]');
  const loadedPages = new Map();
  const pendingPages = new Map();
  const spacerContributions = new Map();
  const total = Number(gallery?.dataset.galleryTotal || 0);
  const pageSize = Number(gallery?.dataset.galleryPageSize || 80);
  const lastPage = Math.max(1, Math.ceil(total / pageSize));

  if (gallery && galleryPages) {
    galleryPages.querySelectorAll(".gallery-page").forEach((page) => {
      loadedPages.set(Number(page.dataset.galleryPage), page);
      wirePreviewImages(page);
    });
  }

  function pagesInOrder() {
    return [...loadedPages.entries()].sort(([left], [right]) => left - right);
  }

  function pageUrl(page) {
    const url = new URL(window.location.href);
    url.searchParams.set("page", String(page));
    return `${url.pathname}${url.search}`;
  }

  function updateDateGroupHeadings(entries) {
    const pageHeadings = entries.map(([, page]) => [...page.querySelectorAll("[data-gallery-date-group]")]);
    pageHeadings.flat().forEach((heading) => { heading.hidden = false; });
    for (let index = 1; index < entries.length; index += 1) {
      const previousHeading = pageHeadings[index - 1].at(-1);
      const currentHeading = pageHeadings[index][0];
      if (previousHeading && currentHeading && previousHeading.dataset.galleryDateGroup === currentHeading.dataset.galleryDateGroup) {
        currentHeading.hidden = true;
      }
    }
  }

  function setSpacer(spacer, height) {
    if (!(spacer instanceof HTMLElement)) return;
    const safeHeight = Math.max(0, height);
    spacer.hidden = safeHeight === 0;
    spacer.style.height = `${safeHeight}px`;
  }

  function updateGalleryControls() {
    if (!gallery || !status) return;
    const entries = pagesInOrder();
    if (!entries.length) return;
    const firstPage = entries[0][0];
    const lastLoadedPage = entries[entries.length - 1][0];
    const firstItem = (firstPage - 1) * pageSize + 1;
    const lastItem = Math.min(lastLoadedPage * pageSize, total);

    if (previousWrap && previousLink) {
      previousWrap.hidden = firstPage <= 1;
      previousLink.href = pageUrl(firstPage - 1);
    }
    if (nextWrap && nextLink) {
      nextWrap.hidden = lastLoadedPage >= lastPage;
      nextLink.href = pageUrl(lastLoadedPage + 1);
    }
    if (pagePreviousLink) {
      pagePreviousLink.hidden = firstPage <= 1;
      pagePreviousLink.href = pageUrl(firstPage - 1);
    }
    if (pageNextLink) {
      pageNextLink.hidden = lastLoadedPage >= lastPage;
      pageNextLink.href = pageUrl(lastLoadedPage + 1);
    }
    updateDateGroupHeadings(entries);
    if (pageLabel) pageLabel.textContent = `Páginas ${firstPage}-${lastLoadedPage} de ${lastPage}`;
    status.textContent = `Itens ${total ? firstItem : 0}-${lastItem} de ${total} · Páginas ${firstPage}-${lastLoadedPage} de ${lastPage}`;
  }

  function evictPage(pageNumber, side) {
    const page = loadedPages.get(pageNumber);
    if (!page) return;
    const height = page.getBoundingClientRect().height;
    if (side === "before") {
      const currentHeight = Number.parseFloat(beforeSpacer?.style.height || "0") || 0;
      const contribution = height + PAGE_GAP;
      spacerContributions.set(`before:${pageNumber}`, contribution);
      setSpacer(beforeSpacer, currentHeight + contribution);
    } else {
      const currentHeight = Number.parseFloat(afterSpacer?.style.height || "0") || 0;
      const contribution = height + PAGE_GAP;
      spacerContributions.set(`after:${pageNumber}`, contribution);
      setSpacer(afterSpacer, currentHeight + contribution);
    }
    page.remove();
    loadedPages.delete(pageNumber);
  }

  function restoreFromSpacer(pageNumber, side) {
    const key = `${side}:${pageNumber}`;
    const contribution = spacerContributions.get(key);
    const spacer = side === "before" ? beforeSpacer : afterSpacer;
    const height = Number.parseFloat(spacer?.style.height || "0") || 0;
    if (contribution !== undefined) setSpacer(spacer, height - contribution);
    spacerContributions.delete(key);
  }

  function trimWindow(direction) {
    let entries = pagesInOrder();
    while (entries.length > MAX_RENDERED_PAGES) {
      if (direction === "previous") {
        evictPage(entries[entries.length - 1][0], "after");
      } else {
        evictPage(entries[0][0], "before");
      }
      entries = pagesInOrder();
    }
  }

  async function loadPage(pageNumber, direction) {
    if (!(galleryPages instanceof HTMLElement) || pageNumber < 1 || pageNumber > lastPage) return null;
    if (loadedPages.has(pageNumber)) return loadedPages.get(pageNumber);
    if (pendingPages.has(pageNumber)) return pendingPages.get(pageNumber);

    const promise = (async () => {
      const entries = pagesInOrder();
      const anchorPage = direction === "previous" ? entries[0]?.[1] : null;
      const anchor = anchorPage?.querySelector(".media-tile") || anchorPage;
      const anchorTop = anchor?.getBoundingClientRect().top;
      const preserveScrollAnchor = direction === "previous" && beforeSpacer instanceof HTMLElement && !beforeSpacer.hidden;
      const response = await fetch(pageUrl(pageNumber), {
        credentials: "same-origin",
        headers: { "X-Requested-With": "XMLHttpRequest" },
      });
      if (!response.ok) throw new Error("A página da galeria não pôde ser carregada.");
      const documentPage = new DOMParser().parseFromString(await response.text(), "text/html");
      const page = documentPage.querySelector(".gallery-page");
      if (!(page instanceof HTMLElement) || Number(page.dataset.galleryPage) !== pageNumber) {
        throw new Error("A resposta não contém uma página válida da galeria.");
      }

      const firstPage = entries[0]?.[0];
      const lastLoadedPage = entries[entries.length - 1]?.[0];
      if (direction === "previous") {
        restoreFromSpacer(pageNumber, "before");
        const reference = loadedPages.get(firstPage);
        galleryPages.insertBefore(page, reference || galleryPages.querySelector('[data-gallery-spacer="after"]'));
      } else {
        restoreFromSpacer(pageNumber, "after");
        galleryPages.insertBefore(page, afterSpacer || null);
      }
      loadedPages.set(pageNumber, page);
      wirePreviewImages(page);
      trimWindow(direction);
      updateGalleryControls();

      if (anchor && anchorTop !== undefined && preserveScrollAnchor) {
        window.scrollBy(0, anchor.getBoundingClientRect().top - anchorTop);
      }
      return page;
    })();

    pendingPages.set(pageNumber, promise);
    try {
      return await promise;
    } finally {
      pendingPages.delete(pageNumber);
    }
  }

  async function loadAdjacentPage(direction) {
    const entries = pagesInOrder();
    if (!entries.length) return;
    const pageNumber = direction === "previous" ? entries[0][0] - 1 : entries[entries.length - 1][0] + 1;
    if (pageNumber < 1 || pageNumber > lastPage) return;
    try {
      await loadPage(pageNumber, direction);
    } catch {
      if (status) status.textContent = "Não foi possível carregar mais itens. Tente novamente.";
    }
  }

  if (gallery && galleryPages && previousLink && nextLink) {
    previousLink.addEventListener("click", (event) => {
      event.preventDefault();
      void loadAdjacentPage("previous");
    });
    nextLink.addEventListener("click", (event) => {
      event.preventDefault();
      void loadAdjacentPage("next");
    });
    if (typeof IntersectionObserver === "function") {
      const observer = new IntersectionObserver((entries) => {
        for (const entry of entries) {
          if (!entry.isIntersecting) continue;
          if (entry.target === previousLink && beforeSpacer instanceof HTMLElement && !beforeSpacer.hidden) void loadAdjacentPage("previous");
          if (entry.target === nextLink) void loadAdjacentPage("next");
        }
      }, { rootMargin: "500px 0px" });
      observer.observe(previousLink);
      observer.observe(nextLink);
    }
  }
  pagePreviousLink?.addEventListener("click", (event) => {
    event.preventDefault();
    void loadAdjacentPage("previous");
  });
  pageNextLink?.addEventListener("click", (event) => {
    event.preventDefault();
    void loadAdjacentPage("next");
  });
  updateGalleryControls();

  const dialog = document.getElementById("media-viewer");
  if (!(dialog instanceof HTMLDialogElement)) return;

  const stage = dialog.querySelector("[data-media-viewer-stage]");
  const mediaContent = stage?.querySelector("[data-media-viewer-content]");
  const title = dialog.querySelector("[data-media-viewer-title]");
  const date = dialog.querySelector("[data-media-viewer-date]");
  const kind = dialog.querySelector("[data-media-viewer-kind]");
  const position = dialog.querySelector("[data-media-viewer-position]");
  const detailsLink = dialog.querySelector("[data-media-viewer-details]");
  const fileLink = dialog.querySelector("[data-media-viewer-file]");
  const closeButton = dialog.querySelector("[data-media-viewer-close]");
  const previousButton = dialog.querySelector("[data-media-viewer-previous]");
  const nextButton = dialog.querySelector("[data-media-viewer-next]");
  const shell = dialog.querySelector(".media-dialog-shell");

  if (!stage || !mediaContent || !title || !date || !kind || !position || !detailsLink || !fileLink || !closeButton || !previousButton || !nextButton || !shell) return;

  let opener = null;
  let activeTrigger = null;
  let navigating = false;

  function buildMedia(trigger) {
    const type = trigger.dataset.mediaType === "video" ? "video" : "photo";
    const src = trigger.dataset.mediaSrc || "";
    if (!src) return null;

    if (type === "video") {
      const video = document.createElement("video");
      video.controls = true;
      video.preload = "metadata";
      video.playsInline = true;
      const source = document.createElement("source");
      source.src = src;
      video.appendChild(source);
      video.appendChild(document.createTextNode("Este vídeo pode não ser compatível com o navegador."));
      return video;
    }

    const image = document.createElement("img");
    image.src = src;
    image.alt = trigger.dataset.mediaTitle || "Foto";
    image.decoding = "async";
    return image;
  }

  function updateViewerNavigation(trigger) {
    const index = Number(trigger.dataset.galleryIndex);
    previousButton.disabled = navigating || !Number.isFinite(index) || index <= 0;
    nextButton.disabled = navigating || !Number.isFinite(index) || index >= total - 1;
    position.textContent = Number.isFinite(index) ? `Item ${index + 1} de ${total}` : "";
  }

  function populate(trigger) {
    const media = buildMedia(trigger);
    if (!media) return false;
    mediaContent.querySelector("video")?.pause();
    mediaContent.replaceChildren(media);
    title.textContent = trigger.dataset.mediaTitle || "Mídia";
    date.textContent = trigger.dataset.mediaDate || "";
    kind.textContent = trigger.dataset.mediaType === "video" ? "Vídeo" : "Foto";
    detailsLink.href = trigger.dataset.mediaDetails || trigger.href;
    fileLink.href = trigger.dataset.mediaFile || trigger.href;
    updateViewerNavigation(trigger);
    return true;
  }

  function openViewer(trigger) {
    if (typeof dialog.showModal !== "function") return false;
    if (!populate(trigger)) return false;
    opener = trigger;
    activeTrigger = trigger;
    dialog.showModal();
    document.documentElement.classList.add("media-viewer-open");
    closeButton.focus({ preventScroll: true });
    return true;
  }

  function closeViewer() {
    if (dialog.open) dialog.close();
  }

  async function findMediaAt(index, step) {
    while (index >= 0 && index < total) {
      const pageNumber = Math.floor(index / pageSize) + 1;
      let page = loadedPages.get(pageNumber);
      if (!page) {
        const entries = pagesInOrder();
        const direction = pageNumber < (entries[0]?.[0] || 1) ? "previous" : "next";
        page = await loadPage(pageNumber, direction);
      }
      const trigger = page?.querySelector(`[data-gallery-index="${index}"][data-media-viewer-open]`);
      if (trigger) return trigger;
      index += step;
    }
    return null;
  }

  async function moveViewer(step) {
    if (!activeTrigger || navigating) return;
    const index = Number(activeTrigger.dataset.galleryIndex);
    if (!Number.isFinite(index) || index + step < 0 || index + step >= total) return;
    navigating = true;
    updateViewerNavigation(activeTrigger);
    try {
      const trigger = await findMediaAt(index + step, step);
      if (!trigger) {
        position.textContent = "Não há outra mídia disponível nesta direção.";
        return;
      }
      if (!populate(trigger)) return;
      activeTrigger = trigger;
      opener = trigger;
    } catch {
      position.textContent = "Não foi possível carregar a próxima mídia.";
    } finally {
      navigating = false;
      if (activeTrigger) updateViewerNavigation(activeTrigger);
    }
  }

  gallery?.addEventListener("click", (event) => {
    const trigger = event.target instanceof Element ? event.target.closest("[data-media-viewer-open]") : null;
    if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    if (trigger && openViewer(trigger)) event.preventDefault();
  });
  previousButton.addEventListener("click", () => void moveViewer(-1));
  nextButton.addEventListener("click", () => void moveViewer(1));
  closeButton.addEventListener("click", closeViewer);

  dialog.addEventListener("keydown", (event) => {
    if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
    if (event.target instanceof Element && event.target.closest("input, textarea, select, video, [contenteditable='true']")) return;
    event.preventDefault();
    void moveViewer(event.key === "ArrowLeft" ? -1 : 1);
  });

  // Native <dialog> handles Escape; the close handler releases media and restores focus.
  dialog.addEventListener("click", (event) => {
    if (event.target === dialog) closeViewer();
  });

  dialog.addEventListener("close", () => {
    mediaContent.querySelector("video")?.pause();
    mediaContent.replaceChildren();
    document.documentElement.classList.remove("media-viewer-open");
    if (opener instanceof HTMLElement && opener.isConnected) opener.focus({ preventScroll: true });
    else gallery?.focus({ preventScroll: true });
    opener = null;
    activeTrigger = null;
  });
})();
