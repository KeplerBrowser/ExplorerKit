(operation, argument) => {
  // Each isolated world has its own global. Never put a range on a DOM node.
  const key = Symbol.for("ExplorerKit.Find");
  const session = globalThis[key];
  if (operation === "clear") {
    session?.clear();
    return 0;
  }
  if (operation === "reveal") return session?.reveal(argument) ?? -2;
  if (operation !== "prepare" || !argument || document.contentType !== "text/html" || !document.body) {
    return -1;
  }

  const root = document.documentElement;
  const overlay = session?.root === root ? session.layer : null;
  let staged = [];
  const literal = new RegExp(argument.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"), "giu");

  // Search one inline run at a time. Map rendered UTF-16 offsets back to text
  // nodes even when markup splits a word or whitespace collapses across nodes.
  let text = "";
  const spans = [];
  function append(node, offset, value) {
    if (!value) return;
    spans.push({ node, base: offset - text.length, limit: text.length + value.length });
    text += value;
  }

  function flush(clips) {
    let i = 0;
    for (const match of text.matchAll(literal)) {
      const start = match.index;
      const end = start + match[0].length;
      const range = document.createRange();
      while (spans[i].limit <= start) i++;
      range.setStart(spans[i].node, start + spans[i].base);
      while (spans[i].limit < end) i++;
      range.setEnd(spans[i].node, end + spans[i].base);
      if (firstBox(range, clips)) staged.push({ range, clips });
    }
    spans.length = 0;
    text = "";
  }

  function visit(element, clips) {
    if (element === overlay) return;
    const style = getComputedStyle(element);
    if (element.hidden || style.display === "none" || style.contentVisibility === "hidden") return;
    if (element.matches("script,style,template,noscript")) return;
    if (element.matches("br,input,textarea,select,iframe,[inert]") ||
        element.shadowRoot || style.opacity === "0") {
      flush(clips);
      return;
    }
    const block = style.display !== "inline" && style.display !== "contents";
    if (block) flush(clips);
    if (block && element !== root && element !== document.scrollingElement) {
      const x = style.overflowX;
      const y = style.overflowY;
      if (x !== "visible" || y !== "visible") clips = [{ element, x, y }, ...clips];
    }

    if (element.matches("details:not([open])")) {
      const summary = element.querySelector(":scope > summary");
      if (summary) visit(summary, clips);
      flush(clips);
      return;
    }

    const collapse = /^(normal|nowrap|pre-line)$/.test(style.whiteSpace);
    for (const node of element.childNodes) {
      if (node.nodeType === Node.ELEMENT_NODE) {
        visit(node, clips);
      } else if (node.nodeType === Node.TEXT_NODE && style.visibility === "visible") {
        const data = node.data;
        let cursor = 0;
        if (collapse) {
          for (const space of data.matchAll(/[ \t\n\r\f]+/g)) {
            append(node, cursor, data.slice(cursor, space.index));
            if (text && !text.endsWith(" ")) append(node, space.index, " ");
            cursor = space.index + space[0].length;
          }
        }
        append(node, cursor, data.slice(cursor));
      }
    }
    if (block) flush(clips);
  }

  function firstBox(range, clips) {
    for (const box of range.getClientRects()) {
      if (!box.width || !box.height) continue;
      // Test clips from the inside out. A nested scroller can bring text
      // into its viewport even when the text starts outside an outer clip.
      let { left, right, top, bottom } = box;
      const hidden = clips.some(clip => {
        const area = bounds(clip);
        const { element, x, y } = clip;
        if (x !== "visible" && x !== "clip" && element.scrollWidth > element.clientWidth) {
          left = area.left;
          right = area.right;
        }
        if (y !== "visible" && y !== "clip" && element.scrollHeight > element.clientHeight) {
          top = area.top;
          bottom = area.bottom;
        }
        return (x === "clip" && (right <= area.left || left >= area.right)) ||
               (y === "clip" && (bottom <= area.top || top >= area.bottom));
      });
      if (!hidden) return box;
    }
  }

  visit(root, []);
  flush([]);

  // Preparing a replacement must not disturb the last committed marks.
  // Even an empty candidate needs authorization from the document queue.
  if (session?.root === root) return session.stage(staged);
  session?.clear();

  let committed = [], active, layer, shadow;
  function stage(candidate) {
    staged = candidate;
    return candidate.length;
  }

  const viewport = { element: window, x: true, y: true };
  function bounds({ element, x, y }) {
    if (element === window) return { left: 0, top: 0, right: innerWidth, bottom: innerHeight };
    const box = element.getBoundingClientRect();
    const left = box.left + element.clientLeft;
    const top = box.top + element.clientTop;
    return {
      left: x !== "visible" ? left : -Infinity, right: x !== "visible" ? left + element.clientWidth : Infinity,
      top: y !== "visible" ? top : -Infinity, bottom: y !== "visible" ? top + element.clientHeight : Infinity,
    };
  }

  function paint() {
    if (document.documentElement !== root || !layer.isConnected) return;
    const marks = document.createDocumentFragment();
    let activeVisible = false;
    for (const match of committed) {
      for (const box of match.range.getClientRects()) {
        let left = Math.max(0, box.left), right = Math.min(innerWidth, box.right);
        let top = Math.max(0, box.top), bottom = Math.min(innerHeight, box.bottom);
        if (left >= right || top >= bottom) continue;
        for (const clip of match.clips) {
          const area = bounds(clip);
          left = Math.max(left, area.left);
          right = Math.min(right, area.right);
          top = Math.max(top, area.top);
          bottom = Math.min(bottom, area.bottom);
        }
        if (left >= right || top >= bottom) continue;
        if (match === active) activeVisible = true;
        const mark = document.createElement("div");
        const color = match === active ? "rgba(255,125,0,.65)" : "rgba(255,222,0,.45)";
        mark.style.cssText = `position:absolute;left:${left}px;top:${top}px;width:${right-left}px;height:${bottom-top}px;background:${color}`;
        marks.append(mark);
      }
    }
    shadow.replaceChildren(marks);
    return activeVisible;
  }

  function invalidate() {
    clear();
    return -2;
  }

  function reveal(current) {
    const next = staged ?? committed;
    const match = next[current - 1];
    if (!match || document.documentElement !== root || match.range.collapsed) return invalidate();
    // Scroll inner boxes first. Re-read geometry after each instant move.
    for (const clip of [...match.clips, viewport]) {
      const box = firstBox(match.range, match.clips);
      if (!box) return invalidate();
      const area = bounds(clip);
      const left = box.left < area.left || box.right > area.right
        ? (box.left + box.right - area.left - area.right) / 2 : 0;
      const top = box.top < area.top || box.bottom > area.bottom
        ? (box.top + box.bottom - area.top - area.bottom) / 2 : 0;
      if (left || top) clip.element.scrollBy({ left, top, behavior: "instant" });
    }

    committed = next;
    staged = undefined;
    active = match;
    if (layer?.parentNode !== root) {
      layer?.remove();
      layer = document.createElement("div");
      layer.style.cssText = "all:initial!important;display:block!important;position:fixed!important;inset:0!important;pointer-events:none!important;contain:strict!important;z-index:2147483647!important";
      shadow = layer.attachShadow({ mode: "closed" });
      root.append(layer);
      addEventListener("scroll", paint, true);
      addEventListener("resize", paint);
    }
    return paint() ? current : invalidate();
  }

  function clear() {
    removeEventListener("pagehide", clear, true);
    removeEventListener("scroll", paint, true);
    removeEventListener("resize", paint);
    shadow?.replaceChildren();
    layer?.remove();
    delete globalThis[key];
  }

  globalThis[key] = { root, get layer() { return layer; }, stage, reveal, clear };
  addEventListener("pagehide", clear, true);
  return staged.length;
}
