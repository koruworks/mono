# Morning desk

A starter Frond for the start of a day. Today's tasks are on the left, in
Koru's own task list. The workspace's pages and folders are in the middle,
with a field to find one by its name. The pages you open are on the right, in
tabs, in Koru's own editor.

In a tab of Koru, beside your pages:

```powershell
$env:KORU_ENABLE_FROND = "1"
$env:KORU_FROND_TABS = "examples/fronds/morning-desk"
koru
```

Several folders, with `;` between them, open one tab each. In a window of its
own:

```powershell
$env:KORU_ENABLE_FROND = "1"
koru --frond examples/fronds/morning-desk
```

The files are the same as [Research Lab](../research-lab/README.md)'s, and so
is everything about saving a change while it is open and trying it without a
window.
