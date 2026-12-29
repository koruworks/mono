// The `koru` object a Frond is handed, over the few native calls in `native`.
//
// Everything it uses is taken here, before the Frond runs, so a Frond that
// replaces a global breaks its own copy and not this one.
(native) => {
  const { parse } = JSON;
  const { freeze } = Object;

  // The listing is parsed once per change to the workspace, and shared: it is
  // frozen, so a Frond that sorts or filters it works on a copy of its own.
  let held = { stamp: -1, rows: null };
  const documents = () => {
    const stamp = native.stamp();
    if (held.stamp !== stamp || held.rows === null) {
      const rows = parse(native.documents());
      for (let i = 0; i < rows.length; i++) freeze(rows[i]);
      held = { stamp, rows: freeze(rows) };
    } else {
      native.requireDocuments();
    }
    return held.rows;
  };

  return freeze({
    workspace: () => freeze(parse(native.workspace())),
    documents,
    locale: () => native.locale(),
    dir: () => (native.rtl() ? "rtl" : "ltr"),
    t: (key, vars) => {
      const said = native.word(`${key}`);
      if (vars === undefined || vars === null) return said;
      return said.replace(/\{(\w+)\}/g, (whole, name) =>
        name in vars ? `${vars[name]}` : whole,
      );
    },
    openDocument: (id) => {
      const code = native.openDocument(`${id}`);
      return freeze(code === "" ? { ok: true } : { ok: false, code });
    },
    hostLabel: (token) => native.hostLabel(`${token}`),
  });
};
