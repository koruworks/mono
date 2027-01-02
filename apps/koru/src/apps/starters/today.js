// Today desk: today's tasks on the left, and the page you are working on to
// the right, in tabs. Pressing a task opens the page it is on.
//
// Koru calls these functions. `init` makes the state, `onEvent` answers what a
// person did with the next state, and `render` says what the app is made of.

export function init() {
  return {};
}

export function onEvent(state) {
  return state;
}

export function render() {
  return {
    root: {
      type: "Split",
      width: 360,
      divider: true,
      children: [
        { type: "HostSlot", id: "today", slot: "tasks_view", bucket: "today" },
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
