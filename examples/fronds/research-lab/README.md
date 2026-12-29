# Research Lab

A starter Frond: a Koru window described in JavaScript. It lists the
workspace's pages and folders, with a field to find one by its name. Folders
open and close, and picking a page opens it in a tab beside the list, in Koru's
own editor. Today's tasks are beside that, in Koru's own task list: a task
opens where it was written, and **Tasks** hides or shows them.

```powershell
$env:KORU_ENABLE_FROND = "1"
koru --frond examples/fronds/research-lab
```

- `manifest.json` names the Frond and what it may read and use.
- `frond.js` is the whole of it: `init`, `onEvent`, `render`, and `onReload`,
  which keeps the open folders open when you save a change.
- `locales/` holds its words, one file for each of Koru's languages.

Save a change while the window is open and it shows at once; what you are
writing stays. If the change has an error, the window says so underneath and
goes on with the version before it. To try a Frond without a window:

```powershell
koru --frond-check examples/fronds/research-lab
```

It prints what is wrong as JSON and exits with 0 when the Frond can open.
[`koru-frond.d.ts`](../koru-frond.d.ts) lists everything a Frond can say, and
gives an editor completion for it.

**Classic Koru** in the caption, or `Ctrl+Shift+B`, goes back to the ordinary
window. Set `KORU_FROND_DEBUG=1` to have `koru.log` say what each turn cost.
