-- A deleted Routine keeps its row, off and with no next run, so the runs and
-- review cards it already made keep pointing at it (2026-11-24). The column
-- itself is added by the migration's `columns`, so a database that received
-- it early is not failed by a second ALTER.
SELECT 1;
