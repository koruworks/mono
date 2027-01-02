// Focus: one page and nothing else. The list of pages is there to pick one
// from, and hides when you do not need it.
//
// Koru calls these functions. `init` makes the state, `onEvent` answers what a
// person did with the next state, and `render` says what the app is made of.

export function init() {
  return { list: true, filter: "", active: null };
}

// Runs instead of `init` when the app changes while it is open, so the page
// you are on stays open.
export function onReload(before) {
  return { ...init(), ...before };
}

export function onEvent(state, event, koru) {
  switch (event.type) {
    case "click":
      return event.id === "toggle" ? { ...state, list: !state.list } : state;
    case "input":
      return { ...state, filter: event.value };
    case "select":
      // Koru decides what is showing. The mark waits until it says so.
      koru.openDocument(event.itemId);
      return state;
    case "document_opened":
      return { ...state, active: event.documentId };
    default:
      return state;
  }
}

function pages(state, koru) {
  const word = state.filter.trim().toLocaleLowerCase();
  const empty = word === "" ? "empty" : "nothing";
  return {
    type: "Column",
    fill: "panel",
    pad: "m",
    gap: "m",
    align: "stretch",
    children: [
      { type: "Input", id: "filter", placeholder: koru.t("filter") },
      {
        type: "VirtualList",
        id: "pages",
        label: koru.t("pages"),
        emptyTitle: koru.t(`${empty}.title`),
        emptyBody: koru.t(`${empty}.body`),
        items: koru
          .documents()
          .filter((doc) => doc.kind === "page" && doc.title.toLocaleLowerCase().includes(word))
          .map((doc) => ({
            id: doc.id,
            label: doc.title || koru.hostLabel("untitled"),
            icon: "page",
            selected: doc.id === state.active,
          })),
      },
    ],
  };
}

export function render(state, koru) {
  const page = {
    type: "Column",
    align: "stretch",
    children: [
      {
        type: "Row",
        pad: "s",
        children: [
          {
            type: "Button",
            id: "toggle",
            label: koru.t(state.list ? "hide" : "show"),
            icon: state.list ? "close" : "search",
            kind: "ghost",
          },
        ],
      },
      { type: "HostSlot", id: "editor", slot: "document_editor" },
    ],
  };
  if (!state.list) return { root: page };
  return {
    root: { type: "Split", width: 280, divider: true, children: [pages(state, koru), page] },
  };
}
