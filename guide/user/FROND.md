# Fronds: a Koru window you describe

**Experimental, Windows only, and off by default.** What a Frond can say may
change until Fronds can be shared.

A Frond is a folder with a small JavaScript program that says what a Koru
window is made of: which lists, buttons and fields, and where Koru's own editor
and task list go. Koru draws it, in Koru's own style, over the pages and tasks
you already have. Nothing is copied: a page you write in a Frond is the same
page everywhere.

## Open one

```powershell
$env:KORU_ENABLE_FROND = "1"
koru --frond examples/fronds/research-lab
```

It opens the workspace you last used. `--workspace <id>` picks another. An
ordinary Koru window can stay open beside it.

The starter shows your pages and folders, a field to find one by name, the
editor with its tabs, and today's tasks.

| To | Do |
| --- | --- |
| Go back to the ordinary window | **Classic Koru** in the caption, or `Ctrl+Shift+B` |
| Move between the list, the editor and the tasks | `F6` |
| Go to the next or last tab, or close one | `Ctrl+Tab`, `Ctrl+Shift+Tab`, `Ctrl+W` |

Closing the window closes the Frond. The tabs you had open, and what the Frond
itself remembers, are not kept for next time.

## Change it

Copy `examples/fronds/research-lab`, open the copy with `--frond`, and edit
`frond.js` in any editor, or ask a coding agent to. **Saving is enough**: the
open window changes at once, and says *Reloaded* in the caption. The page you
are writing, its undo, your tabs and the tasks stay as they are.

The program exports three functions:

```js
export function init() {
  return { pressed: 0 };
}

export function onEvent(state, event, koru) {
  return event.type === "click" ? { pressed: state.pressed + 1 } : state;
}

export function render(state, koru) {
  return {
    root: {
      type: "Column",
      pad: "l",
      gap: "m",
      align: "start",
      children: [
        { type: "Text", role: "title", text: koru.workspace().name },
        { type: "Button", id: "more", label: `Pressed ${state.pressed} times` },
      ],
    },
  };
}
```

A fourth, `onReload(before)`, is given the last state after you save a change
and returns the one to go on with. Without it a Frond starts over.

[`koru-frond.d.ts`](../../examples/fronds/koru-frond.d.ts) lists every element,
event and `koru` function. An editor that reads TypeScript completes them if the
file says `// @ts-check`, as the starter does.

`manifest.json` names the Frond and what it may use. What it does not name is
refused:

| Capability | Lets it |
| --- | --- |
| `workspace:read` | Read the workspace's name |
| `docs:read` | List the titles of your pages and folders |
| `host:document_editor` | Show the editor, and open pages in it |
| `host:tasks_view` | Show the task list |

`locales/<language>.json` holds its words, which `koru.t("key")` reads. In
Arabic Koru turns the Frond's own layout round by itself.

## When it goes wrong

- **A change with an error in it** is not used. The version before it goes on,
  and a strip at the bottom says what is wrong and where. Save it mended and
  the strip goes.
- **The first version has an error.** The whole window says so, and opens by
  itself once it is mended.
- **It gets stuck**, in a loop say. Koru stops the call after half a second and
  starts the Frond again. After three times in a minute it leaves it stopped,
  until you change it or press **Retry**. The editor works all the while.
- **The folder is gone.** What is open goes on, and the strip says that the
  folder cannot be read.

To try a Frond without opening a window:

```powershell
koru --frond-check examples/fronds/research-lab
```

It draws the Frond over a made-up workspace, in every language, presses what
it shows, and prints what went wrong as JSON. It exits with 0 when the Frond
can open and 1 when it cannot.

## What it can reach

A Frond has no files, no network and no clipboard. It runs apart from the
window with 128 MiB of memory. It reads titles, not what is in your pages, and
changes nothing itself: you do, in the editor and the task list. Koru's log
records that a Frond failed and on which line, never its message.

## Not yet

- Making, renaming, moving or trashing pages from the Frond's own controls.
- Search inside pages, files, canvases, chats, Bots and terminals.
- The `…` menu on a task, and links that open a window of their own.
- Another workspace or profile, or Settings, from inside the window.
- Android, iOS, macOS and Linux.

For all of these, **Classic Koru** is one press away.
