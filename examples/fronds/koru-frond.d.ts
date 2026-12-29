// What Koru and a Frond say to each other.
//
// Written by hand, and held to the code by
// `crates/koru-frond-runtime/src/contract_tests.rs`: a node, a field, a word,
// an event or a `koru` method that is here and not there, or there and not
// here, fails the build.
//
// **Unstable.** `manifest_version` 1 may change until Fronds can be shared.

/** `manifest.json`, beside the entry. At most 16 KiB, and nothing else in it. */
export interface Manifest {
  manifest_version: 1;
  /** Small letters, digits, dots and dashes, starting with a letter. */
  id: string;
  name: string;
  version: string;
  /** A `.js` file in the folder, as a relative path with `/`. */
  entry: string;
  capabilities: Capability[];
}

/** Everything a Frond may ask for. What is not declared is refused at the call. */
export type Capability =
  /** `koru.workspace()` */
  | "workspace:read"
  /** `koru.documents()` */
  | "docs:read"
  /** `koru.openDocument()`, and the `document_editor` slot. */
  | "host:document_editor"
  /** The `tasks_view` slot. */
  | "host:tasks_view";

// ------------------------------------------------------ what the entry exports

/**
 * The entry exports these as functions named `init`, `onEvent`, `render` and,
 * if it likes, `onReload`. Loading and the first of them have 1 second
 * together, each later call half a second, and all of it 128 MiB.
 */
export interface Frond<State> {
  init(koru: Koru): State;
  /** The next state. Returning nothing keeps `state`, changed in place or not. */
  onEvent(state: State, event: FrondEvent, koru: Koru): State | void;
  /** Says what to show, and may ask for nothing: no `koru.openDocument` here. */
  render(state: State, koru: Koru): Rendered;
  /**
   * Runs instead of `init` when the Frond's files were saved while its window
   * is open. `before` is the last state, as JSON would carry it. Without this,
   * or if it throws, the Frond starts from `init`.
   */
  onReload?(before: State, koru: Koru): State | void;
}

export interface Rendered {
  /**
   * In the window's caption, where the Frond's name is otherwise. No
   * `VirtualList`, `Scroll` or `HostSlot` in it.
   */
  caption?: Node;
  root: Node;
}

// --------------------------------------------------------------------- `koru`

export interface Koru {
  /** Needs `workspace:read`. */
  workspace(): { readonly id: string; readonly name: string };
  /**
   * Every page and folder that is not in the Trash, flat and in Koru's order.
   * Frozen, and the same array until something changes. Needs `docs:read`.
   */
  documents(): readonly DocumentRow[];
  /**
   * Show a page in the `document_editor` slot, in a tab if there is a
   * `TabStrip`. `ok` means it is on its way: a `document_opened` event says it
   * is there. Needs `host:document_editor`, and throws inside `render`.
   */
  openDocument(id: string): { ok: true } | { ok: false; code: OpenRefusal };
  /** The language Koru is in, as a tag such as `pt-BR`. */
  locale(): string;
  dir(): "ltr" | "rtl";
  /** A word from `locales/<locale>.json`, else the English one, else `key`. */
  t(key: string, vars?: Record<string, string | number>): string;
  /** One of Koru's own words, in the language it is in. */
  hostLabel(token: "untitled"): string;
}

export type OpenRefusal = "document_gone" | "document_trashed" | "not_a_document";

export interface DocumentRow {
  readonly id: string;
  readonly parentId: string | null;
  readonly ordinal: number;
  readonly title: string;
  readonly kind: "page" | "folder";
}

// -------------------------------------------------------------------- events

export type FrondEvent =
  /** A `Button` was pressed. */
  | { type: "click"; id: string }
  /** A row of a `VirtualList` was pressed, or Enter on it. */
  | { type: "select"; id: string; itemId: string }
  /** A row's arrow. `expanded` is what the person asked for. */
  | { type: "toggle_expand"; id: string; itemId: string; expanded: boolean }
  /** What is in an `Input` now. Quick typing arrives as one of these. */
  | { type: "input"; id: string; value: string }
  | { type: "tab_selected"; id: string; documentId: string }
  | { type: "tab_closed"; id: string; documentId: string }
  /** Another page is in the editor. Not said for one that was already there. */
  | { type: "document_opened"; slotId: string; documentId: string; source: OpenedBy };

export type OpenedBy = "editor_link" | "command" | "tasks_view";

// --------------------------------------------------------------------- nodes
//
// At most 4,096 nodes, 32 deep, 20,000 rows in a list and 4,096 bytes in one
// text. An `id` is unique in the tree. A field that is not listed is refused.

export type Node =
  | Column
  | Row
  | Box
  | Spacer
  | Divider
  | Text
  | Icon
  | Badge
  | Button
  | Input
  | VirtualList
  | Split
  | Scroll
  | TabStrip
  | HostSlot;

export type Gap = "none" | "s" | "m" | "l" | "xl";
/** `start` is where reading starts: the right, in Arabic. */
export type AlignTo = "start" | "center" | "end" | "stretch";
export type Fill = "ground" | "panel" | "raised";
export type TextRole = "title" | "heading" | "body" | "label" | "meta";
export type TextInk = "primary" | "secondary" | "hint" | "accent" | "notice";
export type IconSize = "s" | "m" | "l";
export type IconName =
  | "page"
  | "folder"
  | "folder_open"
  | "task"
  | "search"
  | "calendar"
  | "clock"
  | "star"
  | "tag"
  | "plus"
  | "check"
  | "close"
  | "info"
  | "warning";
export type Tone = "neutral" | "accent" | "attention";
export type ButtonKind = "primary" | "secondary" | "ghost";
export type SlotName = "document_editor" | "tasks_view";
export type BucketName = "today" | "next" | "upcoming" | "later" | "completed";
export type Density = "compact" | "comfortable";

interface Stack {
  gap?: Gap;
  pad?: Gap;
  align?: AlignTo;
  fill?: Fill;
  /** Take a share of the room the parent has left over. */
  grow?: boolean;
  /** Logical pixels, 0 to 10,000. */
  width?: number;
  height?: number;
  children?: Node[];
}

export interface Column extends Stack {
  type: "Column";
}

export interface Row extends Stack {
  type: "Row";
}

export interface Box extends Stack {
  type: "Box";
}

export interface Spacer {
  type: "Spacer";
}

export interface Divider {
  type: "Divider";
}

export interface Text {
  type: "Text";
  text: string;
  role?: TextRole;
  ink?: TextInk;
  /** Onto more lines, where it is otherwise cut short. */
  wrap?: boolean;
  grow?: boolean;
}

export interface Icon {
  type: "Icon";
  icon: IconName;
  size?: IconSize;
  ink?: TextInk;
}

export interface Badge {
  type: "Badge";
  label: string;
  tone?: Tone;
}

export interface Button {
  type: "Button";
  id: string;
  label: string;
  icon?: IconName;
  kind?: ButtonKind;
  selected?: boolean;
  disabled?: boolean;
}

/** A line to type in. Koru holds the words; a Frond hears them as `input`. */
export interface Input {
  type: "Input";
  id: string;
  /** Shown while it is empty, and its name for a screen reader. */
  placeholder?: string;
  /** Another value than last time empties the field. */
  resetToken?: number | string;
}

/** The only list. It scrolls itself, and only the rows in view cost anything. */
export interface VirtualList {
  type: "VirtualList";
  id: string;
  /** What a screen reader calls it. */
  label?: string;
  density?: Density;
  emptyTitle?: string;
  emptyBody?: string;
  items?: VirtualRow[];
}

export interface VirtualRow {
  id: string;
  label: string;
  secondary?: string;
  icon?: IconName;
  depth?: number;
  /** The Frond's own mark, for the page that is open say. */
  selected?: boolean;
  badge?: string;
  hasChildren?: boolean;
  expanded?: boolean;
}

/** Two parts side by side. The first has `width`, or `ratio` of the room. */
export interface Split {
  type: "Split";
  width?: number;
  ratio?: number;
  divider?: boolean;
  children: [Node, Node];
}

/** A small panel that scrolls. No `VirtualList`, `Scroll` or `HostSlot` in it. */
export interface Scroll {
  type: "Scroll";
  id: string;
  label?: string;
  gap?: Gap;
  pad?: Gap;
  children?: Node[];
}

/** Where the open pages' tabs go. At most one; without it there are no tabs. */
export interface TabStrip {
  type: "TabStrip";
  id: string;
}

/** Where a part of Koru goes, whole. At most one of each. */
export interface HostSlot {
  type: "HostSlot";
  id: string;
  slot: SlotName;
  /** `tasks_view` only, and not with `listId`. `today` when neither is given. */
  bucket?: BucketName;
  listId?: string;
}
