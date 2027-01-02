// Planner: your tasks by when they are due, one list at a time, with the page
// a task is on beside it.
//
// Koru calls these functions. `init` makes the state, `onEvent` answers what a
// person did with the next state, and `render` says what the app is made of.

const BUCKETS = ["today", "next", "upcoming", "later", "completed"];

export function init() {
  return { bucket: "today" };
}

// Runs instead of `init` when the app changes while it is open, so the list
// you were on stays the one you are on.
export function onReload(before) {
  return BUCKETS.includes(before?.bucket) ? { bucket: before.bucket } : init();
}

export function onEvent(state, event) {
  if (event.type === "click" && event.id.startsWith("bucket:")) {
    return { ...state, bucket: event.id.slice("bucket:".length) };
  }
  return state;
}

export function render(state, koru) {
  return {
    root: {
      type: "Column",
      align: "stretch",
      children: [
        {
          type: "Row",
          fill: "panel",
          pad: "s",
          gap: "s",
          children: BUCKETS.map((bucket) => ({
            type: "Button",
            id: `bucket:${bucket}`,
            label: koru.t(bucket),
            kind: "ghost",
            selected: bucket === state.bucket,
          })),
        },
        { type: "Divider" },
        {
          type: "Split",
          ratio: 0.45,
          divider: true,
          children: [
            { type: "HostSlot", id: "tasks", slot: "tasks_view", bucket: state.bucket },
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
      ],
    },
  };
}
