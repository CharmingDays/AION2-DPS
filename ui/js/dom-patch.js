// Updates an element's children to match an HTML string without rebuilding them.
// The meter and overlay get a snapshot several times a second; setting innerHTML
// each time throws away every row and makes the browser lay out and paint it all
// again. patch() keeps the existing nodes and changes only the text and
// attributes that differ. A child with a data-id is matched by that id (so a
// row follows its player when the order changes); others are matched by position.
(function (root) {
  const template = typeof document !== 'undefined' ? document.createElement('template') : null;

  const idOf = (node) => (node.nodeType === 1 ? node.getAttribute('data-id') : null);

  function sameKind(a, b) {
    return a.nodeType === b.nodeType && (a.nodeType !== 1 || a.nodeName === b.nodeName);
  }

  function patchAttributes(live, next) {
    for (const { name } of Array.from(live.attributes)) {
      if (!next.hasAttribute(name)) live.removeAttribute(name);
    }
    for (const { name, value } of Array.from(next.attributes)) {
      if (live.getAttribute(name) !== value) live.setAttribute(name, value);
    }
  }

  function patchNode(live, next) {
    if (live.nodeType !== 1) {
      if (live.nodeValue !== next.nodeValue) live.nodeValue = next.nodeValue;
      return;
    }
    patchAttributes(live, next);
    patchChildren(live, next);
  }

  function patchChildren(parent, source) {
    const wanted = Array.from(source.childNodes);
    const keyed = new Map();
    for (const child of Array.from(parent.childNodes)) {
      const id = idOf(child);
      if (id != null) keyed.set(id, child);
    }
    wanted.forEach((next, i) => {
      const id = idOf(next);
      const here = parent.childNodes[i] || null;
      let live = id != null ? keyed.get(id) : here && idOf(here) == null ? here : null;
      if (live && sameKind(live, next)) {
        if (live !== here) parent.insertBefore(live, here);
        patchNode(live, next);
      } else {
        parent.insertBefore(document.importNode(next, true), here);
      }
    });
    while (parent.childNodes.length > wanted.length) parent.lastChild.remove();
  }

  /** Make el's children match html. */
  function html(el, markup) {
    template.innerHTML = markup;
    patchChildren(el, template.content);
  }

  root.domPatch = { html };
})(typeof window !== 'undefined' ? window : globalThis);
