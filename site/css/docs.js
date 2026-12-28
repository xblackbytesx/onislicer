// SPDX-License-Identifier: AGPL-3.0-or-later
// The search of the documentation, and nothing else. mdBook writes the index; it is only fetched
// once someone goes to the search field.
const root = document.currentScript.dataset.root;
const form = document.querySelector(".docs-search");
const field = form.querySelector("input");
const status = form.querySelector("[role=status]");
const list = form.querySelector("ol");
form.hidden = false;

const load = (file) =>
  new Promise((done, failed) => {
    const script = document.createElement("script");
    script.src = root + file;
    script.onload = done;
    script.onerror = failed;
    document.head.append(script);
  });

let index;
const ready = () =>
  (index ??= (async () => {
    window.search = {};
    await Promise.all([load("elasticlunr.min.js"), load("searchindex.js")]);
    return elasticlunr.Index.load(window.search.index);
  })());

async function search() {
  let found;
  try {
    const pages = await ready();
    const words = field.value.trim();
    if (!words) {
      status.textContent = "";
      list.replaceChildren();
      return;
    }
    found = pages.search(words, { ...window.search.search_options, bool: "AND" });
  } catch {
    index = undefined;
    status.textContent = "The search could not be loaded.";
    return;
  }
  found = found.slice(0, window.search.results_options.limit_results);
  status.textContent = found.length ? "" : "Nothing found.";
  list.replaceChildren(
    ...found.map(({ ref, doc }) => {
      const link = document.createElement("a");
      link.href = root + window.search.doc_urls[ref];
      link.textContent = doc.title;
      const where = document.createElement("span");
      where.className = "note";
      const page = doc.breadcrumbs.split(" » ").at(-2);
      where.textContent = page === doc.title ? "" : page;
      const item = document.createElement("li");
      item.append(link, " ", where);
      return item;
    }),
  );
}

field.addEventListener("focus", () => ready().catch(() => (index = undefined)), { once: true });
field.addEventListener("input", search);
form.addEventListener("submit", (event) => {
  event.preventDefault();
  list.querySelector("a")?.click();
});
