-- **Seen lists** (2026-11-25): what a Bot's Routines have already reported,
-- by name, so a run reports only what is new. One row per item; adding an
-- item already there changes nothing, which is what makes two overlapping
-- runs safe. A list is capped, its oldest items dropped first.
CREATE TABLE IF NOT EXISTS seen_items (
    bot TEXT NOT NULL,
    list TEXT NOT NULL,
    item TEXT NOT NULL,
    added_at_ms INTEGER NOT NULL,
    PRIMARY KEY (bot, list, item)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS seen_items_by_age ON seen_items (bot, list, added_at_ms);
