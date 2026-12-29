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
- `frond.js` is the whole of it: `init`, `onEvent` and `render`.
- `locales/` holds its words, one file for each of Koru's languages.

**Classic Koru** in the caption, or `Ctrl+Shift+B`, goes back to the ordinary
window. Set `KORU_FROND_DEBUG=1` to have `koru.log` say what each turn cost.
