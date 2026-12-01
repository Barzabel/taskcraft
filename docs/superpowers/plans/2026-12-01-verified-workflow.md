# Verified development tasks

The approved card-level route is developer → independent tester → human acceptance.
The operator supplies the expected observation when enrolling a backlog or pending card.
The same card enters the existing pending queue once per stage. Registered agents use
the normal claim, next and wait operations. Existing cards use the original workflow.

1. Store the criterion, candidate revision and attempts in the task's atomic JSON record.
   Record a fresh attempt on claim or reclaim. Keep checkpoints and completed attempts.
   Require a live registration, task lease and matching attempt for worker writes.
2. Provide enrollment, checkpoint, submission, review and release through CLI and MCP.
   Compare the tester's observed output with the criterion and check exit code and revision.
   A failed review queues development again. A successful review enables human acceptance.
   Show the evidence and attempt history in the drawer.
3. Exercise stale claims, role isolation, legacy cards, failed and successful reviews
   and human acceptance. Fix the bus probe to check the IDs of newly created tail tasks.
