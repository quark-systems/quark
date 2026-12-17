import { describe, expect, it } from "vitest";
import { describeVersion } from "./buildVersion";
import { buildText, changesUrl, parseVersion } from "./build";

describe("build identity", () => {
  it("matches the Rust crate's formatting", () => {
    expect(describeVersion("0.5.0", "v0.5.0-0-gabc123").version).toBe("0.5.0");
    expect(describeVersion("0.5.0", "v0.5.0-51-gabc123\n").version).toBe("0.5.0+51.gabc123");
    expect(describeVersion("0.5.0", "v0.5.0-51-gabc123-dirty").version).toBe("0.5.0+51.gabc123.dirty");
    expect(describeVersion("0.5.1", "v0.5.0-3-gabc123").version).toBe("0.5.1+gabc123");
    expect(describeVersion("0.5.0", "abc123").version).toBe("0.5.0+gabc123");
    expect(describeVersion("0.5.0", "").version).toBe("0.5.0");
  });
  it("reads a version back and words it", () => {
    const b = parseVersion("0.5.0-beta.2+51.gdefcd16d17d2");
    expect(b).toMatchObject({ release: "0.5.0-beta.2", commit: "defcd16d17d2", commitsAfter: 51, dirty: false });
    expect(buildText(b)).toBe("51 changes after 0.5.0-beta.2");
    expect(changesUrl(b)).toBe("https://github.com/quark-systems/quark/compare/v0.5.0-beta.2...defcd16d17d2");
    expect(buildText(parseVersion("0.5.0"))).toBe("Release");
    expect(buildText(parseVersion("0.5.1+gabc.dirty"))).toBe("Not yet released, with changes not yet committed");
  });
});
