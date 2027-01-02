// The Apps page: what an app is, and the ways to start one.
//
// This page is Koru's own, written as an app. Koru acts on its buttons (their
// ids are the contract: `new`, and `starter:<key>` for each starter Koru
// has); the script only says what is on the page.

const STARTERS = [
  ["today", "calendar"],
  ["planner", "task"],
  ["focus", "star"],
  ["board", "folder"],
];

export function init() {
  return {};
}

export function onEvent(state) {
  return state;
}

function starter(koru, [key, icon]) {
  return {
    type: "Row",
    gap: "m",
    align: "center",
    children: [
      { type: "Button", id: `starter:${key}`, label: koru.t(`starter.${key}`), icon, kind: "secondary" },
      { type: "Text", text: koru.t(`starter.${key}.about`), ink: "secondary", wrap: true, grow: true },
    ],
  };
}

export function render(state, koru) {
  return {
    root: {
      type: "Scroll",
      id: "page",
      label: koru.t("title"),
      pad: "xl",
      gap: "l",
      children: [
        {
          type: "Column",
          gap: "s",
          children: [
            { type: "Text", text: koru.t("title"), role: "title" },
            { type: "Text", text: koru.t("body"), ink: "secondary", wrap: true },
          ],
        },
        {
          type: "Row",
          children: [{ type: "Button", id: "new", label: koru.t("start"), icon: "plus", kind: "primary" }],
        },
        { type: "Divider" },
        { type: "Text", text: koru.t("starters"), role: "heading" },
        ...STARTERS.map((entry) => starter(koru, entry)),
      ],
    },
  };
}
