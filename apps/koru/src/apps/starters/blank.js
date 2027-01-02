// A new app, with nothing in it yet.
//
// Koru calls these functions. `init` makes the state, `onEvent` answers what a
// person did with the next state, and `render` says what the app is made of.

export function init() {
  return {};
}

export function onEvent(state) {
  return state;
}

export function render(state, koru) {
  return {
    root: {
      type: "Column",
      pad: "xl",
      gap: "s",
      children: [
        { type: "Text", text: koru.t("title"), role: "title" },
        { type: "Text", text: koru.t("body"), ink: "secondary", wrap: true },
      ],
    },
  };
}
