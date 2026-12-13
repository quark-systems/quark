import { describe, expect, it } from "vitest";
import { consoleUrl, invitationLink, pageCluster } from "./cloud";

describe("pageCluster", () => {
  it("reads the Cluster from a /dp/<id>/ base path", () => {
    expect(pageCluster("/dp/dp_0123abc/")).toBe("dp_0123abc");
    expect(pageCluster("/dp/dp_0123abc/index.html")).toBe("dp_0123abc");
  });
  it("is null anywhere else", () => {
    expect(pageCluster("/")).toBeNull();
    expect(pageCluster("/dp/")).toBeNull();
    expect(pageCluster("/app/dp/x/")).toBeNull();
  });
});

describe("invitationLink", () => {
  it("is Quark Cloud's invite page for the code", () => {
    expect(invitationLink("https://quark.example.com/", "inv_abc")).toBe("https://quark.example.com/invite/inv_abc");
  });
});

describe("consoleUrl", () => {
  it("is Quark Cloud's /console/", () => {
    expect(consoleUrl("https://quark.example.com/")).toBe("https://quark.example.com/console/");
  });
});
