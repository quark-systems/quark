// Quark's comment picker, added to every library page the sandbox serves.
// It talks only to the app that framed the page, by postMessage: it reports
// selected words and pinned elements, marks the spots comment threads are
// on, and says where those spots are so their threads line up beside them.
// It never sees what a thread says: only numbers, quotes and states.
(function () {
  "use strict";
  if (window.parent === window) return;
  var CTX = 40;
  var pinMode = false;
  var marks = [];
  var hover = null;
  var post = function (m) { m.quark = m.quark || "picker"; window.parent.postMessage(m, "*"); };

  var style = document.createElement("style");
  style.textContent =
    "[data-quark-hover]{outline:2px dashed #5b8def!important;outline-offset:2px!important;cursor:crosshair!important}" +
    "[data-quark-mark]{outline:2px solid #5b8def!important;outline-offset:2px!important}" +
    "[data-quark-mark=busy]{outline-style:dashed!important}" +
    "[data-quark-mark=changed]{outline-color:#3fa36b!important}" +
    "::highlight(quark-open){background:rgba(91,141,239,.22)}" +
    "::highlight(quark-busy){background:rgba(91,141,239,.38)}" +
    "::highlight(quark-changed){background:rgba(63,163,107,.28)}";
  (document.head || document.documentElement).appendChild(style);

  function pathOf(el) {
    var parts = [];
    while (el && el.nodeType === 1 && el !== document.body && el !== document.documentElement) {
      var tag = el.tagName.toLowerCase();
      var n = 1, sib = el;
      while ((sib = sib.previousElementSibling)) if (sib.tagName === el.tagName) n++;
      parts.unshift(tag + ":nth-of-type(" + n + ")");
      el = el.parentElement;
    }
    return parts.length ? "body > " + parts.join(" > ") : "body";
  }
  function textBefore(node, offset) {
    var r = document.createRange();
    r.setStart(document.body, 0);
    try { r.setEnd(node, offset); } catch (e) { return ""; }
    return r.toString().slice(-CTX);
  }
  function textAfter(node, offset) {
    var r = document.createRange();
    try { r.setStart(node, offset); } catch (e) { return ""; }
    r.setEnd(document.body, document.body.childNodes.length);
    return r.toString().slice(0, CTX);
  }
  function clip(s, n) { s = (s || "").replace(/\s+/g, " ").trim(); return s.length > n ? s.slice(0, n) : s; }

  document.addEventListener("mouseup", function () {
    if (pinMode) return;
    setTimeout(function () {
      var sel = window.getSelection();
      if (!sel || sel.isCollapsed || !sel.rangeCount) return;
      var r = sel.getRangeAt(0);
      var quote = clip(sel.toString(), 500);
      if (!quote) return;
      var box = r.getBoundingClientRect();
      post({ type: "select", top: box.top, bottom: box.bottom, left: box.left,
        anchor: { quote: quote, prefix: textBefore(r.startContainer, r.startOffset), suffix: textAfter(r.endContainer, r.endOffset) } });
    }, 0);
  });
  document.addEventListener("selectionchange", function () {
    var sel = window.getSelection();
    if (!sel || sel.isCollapsed) post({ type: "unselect" });
  });

  document.addEventListener("mouseover", function (e) {
    if (!pinMode) return;
    if (hover) hover.removeAttribute("data-quark-hover");
    hover = e.target && e.target.nodeType === 1 ? e.target : null;
    if (hover && hover !== document.body) hover.setAttribute("data-quark-hover", "");
  }, true);
  document.addEventListener("click", function (e) {
    if (!pinMode) return;
    e.preventDefault();
    e.stopPropagation();
    var el = e.target;
    if (!el || el.nodeType !== 1 || el === document.body) return;
    if (hover) hover.removeAttribute("data-quark-hover");
    var box = el.getBoundingClientRect();
    post({ type: "pin", top: box.top, bottom: box.bottom, left: box.left,
      anchor: { quote: clip(el.innerText || el.textContent || el.getAttribute("aria-label") || el.tagName.toLowerCase(), 300), element: pathOf(el) } });
  }, true);
  document.addEventListener("keydown", function (e) { if (e.key === "Escape" && pinMode) post({ type: "escape" }); });

  // Finds a quote in the page's text: a Range over it, with the context that matches.
  function findRange(m) {
    var walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
    var nodes = [], text = "", n;
    while ((n = walker.nextNode())) { nodes.push([n, text.length]); text += n.nodeValue; }
    var q = m.quote || "", at = -1;
    var tries = [(m.prefix || "") + q + (m.suffix || ""), (m.prefix || "") + q, q + (m.suffix || ""), q];
    for (var i = 0; i < tries.length && at < 0; i++) {
      var j = text.indexOf(tries[i]);
      if (j >= 0) at = j + (i === 0 || i === 1 ? (m.prefix || "").length : 0);
    }
    if (at < 0 || !q) return null;
    var end = at + q.length, r = document.createRange(), set = 0;
    for (var k = 0; k < nodes.length; k++) {
      var node = nodes[k][0], start = nodes[k][1], len = node.nodeValue.length;
      if (!(set & 1) && at <= start + len) { r.setStart(node, at - start); set |= 1; }
      if ((set & 1) && end <= start + len) { r.setEnd(node, end - start); set |= 2; break; }
    }
    return set === 3 ? r : null;
  }
  function elementOf(m) {
    if (!m.element) return null;
    try { return document.querySelector(m.element); } catch (e) { return null; }
  }

  var placed = [];
  function paint() {
    document.querySelectorAll("[data-quark-mark]").forEach(function (el) { el.removeAttribute("data-quark-mark"); });
    var hl = typeof CSS !== "undefined" && CSS.highlights && typeof Highlight !== "undefined";
    var groups = { open: [], busy: [], changed: [] };
    placed = marks.map(function (m) {
      var el = elementOf(m);
      if (el) { el.setAttribute("data-quark-mark", m.state || "open"); return { n: m.n, el: el }; }
      var r = findRange(m);
      if (r && groups[m.state || "open"]) groups[m.state || "open"].push(r);
      return { n: m.n, range: r };
    });
    if (hl) {
      ["open", "busy", "changed"].forEach(function (g) {
        if (groups[g].length) CSS.highlights.set("quark-" + g, new Highlight(...groups[g]));
        else CSS.highlights.delete("quark-" + g);
      });
    }
    report();
  }
  var queued = false;
  function report() {
    if (queued) return;
    queued = true;
    requestAnimationFrame(function () {
      queued = false;
      var tops = {};
      placed.forEach(function (p) {
        var box = p.el ? p.el.getBoundingClientRect() : p.range ? p.range.getBoundingClientRect() : null;
        tops[p.n] = box && (box.width || box.height) ? box.top : null;
      });
      post({ type: "rects", tops: tops });
    });
  }
  window.addEventListener("scroll", report, true);
  window.addEventListener("resize", report);

  window.addEventListener("message", function (e) {
    if (e.source !== window.parent || !e.data || e.data.quark !== "app") return;
    var d = e.data;
    if (d.type === "pin-mode") {
      pinMode = !!d.on;
      if (!pinMode && hover) { hover.removeAttribute("data-quark-hover"); hover = null; }
    } else if (d.type === "marks") {
      marks = Array.isArray(d.marks) ? d.marks : [];
      paint();
    } else if (d.type === "clear-selection") {
      var sel = window.getSelection();
      if (sel) sel.removeAllRanges();
    }
  });
  post({ type: "ready" });
})();
