// A --host-resolver-rules entry sending one loopback port to a closed
// port, so the browser never reaches whatever listens there. The test
// setup and the specs that override launchOptions share it, so the rule
// for 7380 cannot drift between them.
export const refuse = (port: number) => `MAP 127.0.0.1:${port} 127.0.0.1:1`;
