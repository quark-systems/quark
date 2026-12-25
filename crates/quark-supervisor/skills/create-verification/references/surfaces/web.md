# Web app

**Launch and isolate.** Start the repo's dev or preview server on a free port, bound to `127.0.0.1`, with its own data directory or database. Ask the system for the port (bind to 0, or the server's own option) instead of picking a number. Serve the real backend with it where one can run locally; when only a mock can, every proof says "against a mock".

**Doctor.** The page answers with the expected title or build id, the backend's health route answers, and both belong to processes this run recorded.

**Drive.** A headless browser through Playwright, or over the Chrome DevTools Protocol where the repo has no Playwright. Find things as a person does: role and accessible name, label, visible text, then a test id. Start from the address a person would open and click through; do not jump to an inner route unless people can link to it.

**Evidence.** For each step an accessibility snapshot, and a screenshot of the result. Keep the browser's console errors and the failed requests. After a change, reload and look again: what only lived in the page is gone.

**Traps.** Animations and late fetches: wait for the state you expect, never for a number of seconds. Sign-in: sign in once and reuse the saved state, and keep that file out of the evidence.
