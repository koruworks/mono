// Research Lab: the workspace's pages and folders in a sidebar, and the pages
// you opened beside it, in tabs.
//
// Koru calls three functions. `init` makes the state, `onEvent` answers what a
// person did with the next state, and `render` says what the window is made of.

export function init() {
  return { open: [], active: null };
}

function toggled(state, id, expanded) {
  const others = state.open.filter((open) => open !== id);
  return { ...state, open: expanded ? [...others, id] : others };
}

export function onEvent(state, event, koru) {
  switch (event.type) {
    case "select": {
      const doc = koru.documents().find((doc) => doc.id === event.itemId);
      if (doc?.kind === "folder") {
        return toggled(state, doc.id, !state.open.includes(doc.id));
      }
      // Koru decides what is showing. The mark waits until it says so.
      koru.openDocument(event.itemId);
      return state;
    }
    case "toggle_expand":
      return toggled(state, event.itemId, event.expanded);
    case "document_opened":
    case "tab_selected":
      return { ...state, active: event.documentId };
    case "tab_closed":
      return event.documentId === state.active ? { ...state, active: null } : state;
    default:
      return state;
  }
}

// The listing arrives flat, in Koru's order. A folder's rows follow it when it
// is open.
function rows(state, koru) {
  const inside = new Map();
  for (const doc of koru.documents()) {
    const siblings = inside.get(doc.parentId) ?? [];
    siblings.push(doc);
    inside.set(doc.parentId, siblings);
  }
  const open = new Set(state.open);
  const shown = [];
  const add = (parent, depth) => {
    for (const doc of inside.get(parent) ?? []) {
      const expanded = open.has(doc.id);
      shown.push({
        id: doc.id,
        label: doc.title || koru.hostLabel("untitled"),
        icon: doc.kind === "folder" ? "folder" : "page",
        depth,
        selected: doc.id === state.active,
        hasChildren: inside.has(doc.id),
        expanded,
      });
      if (expanded) add(doc.id, depth + 1);
    }
  };
  add(null, 0);
  return shown;
}

export function render(state, koru) {
  return {
    root: {
      type: "Split",
      width: 300,
      divider: true,
      children: [
        {
          type: "Column",
          fill: "panel",
          pad: "m",
          gap: "m",
          align: "stretch",
          children: [
            { type: "Text", role: "heading", text: koru.workspace().name },
            {
              type: "VirtualList",
              id: "documents",
              label: koru.t("documents"),
              emptyTitle: koru.t("empty.title"),
              emptyBody: koru.t("empty.body"),
              items: rows(state, koru),
            },
          ],
        },
        {
          type: "Column",
          align: "stretch",
          children: [
            { type: "TabStrip", id: "tabs" },
            { type: "HostSlot", id: "editor", slot: "document_editor" },
          ],
        },
      ],
    },
  };
}
