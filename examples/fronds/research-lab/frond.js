// Research Lab: the workspace's pages and folders in a sidebar, and the one
// you picked beside it.
//
// Koru calls three functions. `init` makes the state, `onEvent` answers what a
// person did with the next state, and `render` says what the window is made of.

export function init() {
  return { open: [], picked: null };
}

export function onEvent(state, event) {
  switch (event.type) {
    case "select":
      return { ...state, picked: event.itemId };
    case "toggle_expand": {
      const others = state.open.filter((id) => id !== event.itemId);
      return { ...state, open: event.expanded ? [...others, event.itemId] : others };
    }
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
        selected: doc.id === state.picked,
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
  const picked = koru.documents().find((doc) => doc.id === state.picked);
  return {
    root: {
      type: "Row",
      align: "stretch",
      children: [
        {
          type: "Column",
          width: 300,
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
          grow: true,
          pad: "xl",
          gap: "m",
          children: picked
            ? [{ type: "Text", role: "title", text: picked.title || koru.hostLabel("untitled") }]
            : [{ type: "Text", ink: "secondary", wrap: true, text: koru.t("pick") }],
        },
      ],
    },
  };
}
