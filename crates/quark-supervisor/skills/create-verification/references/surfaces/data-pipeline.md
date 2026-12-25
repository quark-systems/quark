# Data pipeline

**Launch and isolate.** Run on a small fixed input kept in the repo (or one pinned by version and checksum) into a schema, database or bucket prefix that only this run writes. The name of the target comes from the run, and the driver refuses to start when it would resolve to a shared one. Never read production data into a run whose evidence others can see.

**Doctor.** The connections work, the target is empty and is this run's, and the input has the expected checksum.

**Drive.** Start the job as its operator does: the scheduler's own command for a DAG, the job's entry point, the transformation tool's run command. Then do what happens in real life: run the same period again, run it with a late and a broken record, stop it halfway and start it again.

**Evidence.** For each output the row count, the schema, and the checks that mean something here (keys unique, no nulls where none belong, totals that match the input). The same numbers for main on the same input, side by side: the difference is what the change does. The run's log and, where there is one, its lineage.

**Traps.** A run that ends green can write nothing: the count is the proof. Clocks and time zones: fix the run's date. Order is not promised, so compare sorted.
