// Folder board: your folders side by side, with the pages in each. Press a
// page to open it underneath.
//
// Koru calls these functions. `init` makes the state, `onEvent` answers what a
// person did with the next state, and `render` says what the app is made of.

// How many folders are side by side. The buttons above walk through the rest.
const SHOWN = 4;

export function init() {
  return { first: 0, active: null };
}

// Runs instead of `init` when the app changes while it is open, so the page
// you are on stays open.
export function onReload(before) {
  return { ...init(), ...before };
}

// One column for each folder at the top of the workspace, and one before
// them for the pages that are in no folder.
function columns(koru) {
  const docs = koru.documents();
  const pagesIn = (parent) => docs.filter((doc) => doc.kind === "page" && doc.parentId === parent);
  const found = docs
    .filter((doc) => doc.kind === "folder" && doc.parentId === null)
    .map((folder) => ({
      id: folder.id,
      title: folder.title || koru.hostLabel("untitled"),
      pages: pagesIn(folder.id),
    }));
  const loose = pagesIn(null);
  if (loose.length > 0 || found.length === 0) {
    found.unshift({ id: "loose", title: koru.t("loose"), pages: loose });
  }
  return found;
}

export function onEvent(state, event, koru) {
  switch (event.type) {
    case "click":
      if (event.id === "earlier") return { ...state, first: Math.max(0, state.first - SHOWN) };
      if (event.id === "more") return { ...state, first: state.first + SHOWN };
      return state;
    case "select":
      // Koru decides what is showing. The mark waits until it says so.
      koru.openDocument(event.itemId);
      return state;
    case "document_opened":
    case "tab_selected":
      return { ...state, active: event.documentId };
    case "tab_closed":
      return event.documentId === state.active ? { ...state, active: null } : state;
    default:
      return state;
  }
}

function column(state, koru, folder) {
  return {
    type: "Column",
    grow: true,
    gap: "s",
    align: "stretch",
    children: [
      {
        type: "Row",
        gap: "s",
        children: [
          { type: "Text", text: folder.title, role: "heading", grow: true },
          { type: "Badge", label: String(folder.pages.length) },
        ],
      },
      {
        type: "VirtualList",
        id: `folder:${folder.id}`,
        label: folder.title,
        density: "compact",
        emptyTitle: koru.t("none"),
        items: folder.pages.map((page) => ({
          id: page.id,
          label: page.title || koru.hostLabel("untitled"),
          icon: "page",
          selected: page.id === state.active,
        })),
      },
    ],
  };
}

export function render(state, koru) {
  const all = columns(koru);
  // Folders can go while the app is open: never past the last of them.
  const last = Math.max(0, Math.floor((all.length - 1) / SHOWN) * SHOWN);
  const first = Math.min(state.first, last);
  const board = [];
  if (all.length > SHOWN) {
    board.push({
      type: "Row",
      gap: "s",
      children: [
        { type: "Button", id: "earlier", label: koru.t("earlier"), kind: "ghost", disabled: first === 0 },
        { type: "Button", id: "more", label: koru.t("more"), kind: "ghost", disabled: first >= last },
      ],
    });
  }
  board.push({
    type: "Row",
    grow: true,
    gap: "m",
    align: "stretch",
    children: all.slice(first, first + SHOWN).map((folder) => column(state, koru, folder)),
  });
  return {
    root: {
      type: "Column",
      align: "stretch",
      children: [
        { type: "Column", fill: "panel", pad: "m", gap: "m", align: "stretch", height: 240, children: board },
        { type: "Divider" },
        { type: "TabStrip", id: "tabs" },
        { type: "HostSlot", id: "editor", slot: "document_editor" },
      ],
    },
  };
}
