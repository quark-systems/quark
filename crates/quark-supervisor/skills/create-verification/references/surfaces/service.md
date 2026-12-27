# Backend service

**Launch and isolate.** Run the service and what it needs (database, queue, cache) for this run alone: the repo's compose file under its own project name (`docker compose -p <run>`), or local processes on free ports with their own data directories. Apply the migrations the way a deployment does. Fakes are for systems outside your control only, and the driver names each one.

**Doctor.** The health route answers, the schema is at this checkout's version, and the ports belong to this run.

**Drive.** The calls a real client makes, in a user's order: sign up, sign in, create, read back, change, delete. Use the public interface (HTTP, gRPC, WebSocket) and the repo's own client where it ships one. Include what must be refused: no credentials, someone else's record, a bad body, the same request twice.

**Evidence.** Each request with its status, the headers that matter and its body, with tokens cut out. Then the effect: the rows, the message on the queue, the event or email that left, the log line with the request's id.

**Traps.** A 200 is not a proof; read the thing back another way. Work done later (jobs, webhooks) needs a wait for its effect with a limit, and the proof is that effect.
