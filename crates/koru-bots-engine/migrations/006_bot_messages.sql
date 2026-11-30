-- **A Bot's own allowance** (Steven, 2026-11-29: "Are we capping the number
-- of bots? If yes, let's not."): an automatic exchange admits any number of
-- Bots, and each may send 20 messages to other Bots until the person sends
-- one. `chain_bots` already holds who is in the exchange and is emptied by
-- the person's message; it now counts what each has sent. The column itself
-- is added by the migration's `columns`, so a database that received it
-- early is not failed by a second ALTER.
SELECT 1;
