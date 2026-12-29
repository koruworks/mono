// Research Lab: the workspace's pages and folders in a sidebar with a filter,
// the pages you opened beside it, in tabs, and today's tasks.
//
// Koru calls these functions. `init` makes the state, `onEvent` answers what a
// person did with the next state, and `render` says what the window is made of.
// `onReload` runs instead of `init` when this file was saved while the window is
// open, so the folders that are open stay open.
//
// @ts-check
/** @import { FrondEvent, Koru, Node, Rendered, VirtualRow } from "../koru-frond" */
/** @typedef {{ open: string[], active: string | null, filter: string, tasks: boolean }} State */

/** @returns {State} */
export function init() {
  return { open: [], active: null, filter: "", tasks: true };
}

/** @param {State} before @returns {State} */
export function onReload(before) {
  return { ...init(), ...before };
}

/** @param {State} state @param {string} id @param {boolean} expanded @returns {State} */
function toggled(state, id, expanded) {
  const others = state.open.filter((open) => open !== id);
  return { ...state, open: expanded ? [...others, id] : others };
}

/** @param {State} state @param {FrondEvent} event @param {Koru} koru @returns {State} */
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
    case "input":
      return { ...state, filter: event.value };
    case "click":
      return event.id === "show-tasks" ? { ...state, tasks: !state.tasks } : state;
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
/** @param {State} state @param {Koru} koru */
function rows(state, koru) {
  const inside = new Map();
  for (const doc of koru.documents()) {
    const siblings = inside.get(doc.parentId) ?? [];
    siblings.push(doc);
    inside.set(doc.parentId, siblings);
  }
  const open = new Set(state.open);
  /** @type {VirtualRow[]} */
  const shown = [];
  /** @param {string | null} parent @param {number} depth */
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

// With a filter there is no tree: the pages whose names have the word in them,
// each with the folder it is in.
/** @param {State} state @param {Koru} koru @param {string} word @returns {VirtualRow[]} */
function found(state, koru, word) {
  const docs = koru.documents();
  /** @type {Map<string | null, string>} */
  const names = new Map(docs.map((doc) => [doc.id, doc.title]));
  return docs
    .filter((doc) => doc.kind !== "folder" && doc.title.toLocaleLowerCase().includes(word))
    .map((doc) => ({
      id: doc.id,
      label: doc.title,
      secondary: names.get(doc.parentId),
      icon: "page",
      selected: doc.id === state.active,
    }));
}

/** @param {State} state @param {Koru} koru @returns {Node} */
function pages(state, koru) {
  const word = state.filter.trim().toLocaleLowerCase();
  const empty = word === "" ? "empty" : "nothing";
  return {
    type: "VirtualList",
    id: "documents",
    label: koru.t("documents"),
    emptyTitle: koru.t(`${empty}.title`),
    emptyBody: koru.t(`${empty}.body`),
    items: word === "" ? rows(state, koru) : found(state, koru, word),
  };
}

/** @type {Node} */
const editor = {
  type: "Column",
  align: "stretch",
  children: [
    { type: "TabStrip", id: "tabs" },
    { type: "HostSlot", id: "editor", slot: "document_editor" },
  ],
};

/** @type {Node} */
const today = { type: "HostSlot", id: "today", slot: "tasks_view", bucket: "today" };

/** @param {State} state @param {Koru} koru @returns {Rendered} */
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
            {
              type: "Row",
              gap: "s",
              align: "center",
              children: [
                { type: "Text", role: "heading", text: koru.workspace().name, grow: true },
                {
                  type: "Button",
                  id: "show-tasks",
                  label: koru.t("tasks"),
                  kind: "ghost",
                  icon: "task",
                  selected: state.tasks,
                },
              ],
            },
            { type: "Input", id: "filter", placeholder: koru.t("filter") },
            pages(state, koru),
          ],
        },
        state.tasks
          ? { type: "Split", ratio: 0.55, divider: true, children: [editor, today] }
          : editor,
      ],
    },
  };
}
