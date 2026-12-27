// What the board and the graph do beyond their links and form, which work without this file.
// Listeners are on the document because htmx replaces what is below it.

const shown = () => document.querySelector("#panel")?.dataset.task;
/** The task's card, or its link in the list of dropped steps. */
const cardOf = (id) => document.getElementById(`card-${id}`);
/** How far a title of the graph stays from an arrow, in pixels. */
const CLEAR = 12;
let open = shown();

/** The card the mouse or the keyboard came to last. */
function current(event) {
  const card = event?.type !== "focusout" && event?.target.closest(".card");
  return (
    card || document.querySelector(".card:hover") || document.querySelector(".card:focus-visible")
  );
}

/**
 * Marks the blockers of the current card, the cards it blocks, and the arrows to and from it. A
 * blocker that is finished is marked as past, since it holds nothing up any more.
 */
function mark(event) {
  for (const name of ["has-pointed", "blocker", "past", "waits", "pointed", "holds"]) {
    for (const marked of document.querySelectorAll(`.${name}`)) marked.classList.remove(name);
  }
  const card = current(event);
  if (!card) return;
  const blockers = linked(card.dataset.blockedBy);
  const waiting = linked(card.dataset.blocks);
  markAll(blockers.filter(isUnfinished), "blocker");
  markAll(blockers.filter((blocker) => !isUnfinished(blocker)), "past");
  markAll(waiting, "waits");
  if (blockers.length || waiting.length) {
    card.classList.add("pointed");
    card.closest(".board, .graph").classList.add("has-pointed");
    const id = CSS.escape(card.id.slice("card-".length));
    for (const arrow of document.querySelectorAll(`[data-to="${id}"]`)) {
      arrow.classList.add(arrow.classList.contains("met") ? "past" : "blocker");
    }
    for (const arrow of document.querySelectorAll(`[data-from="${id}"]`)) {
      arrow.classList.add("waits");
    }
  }
}

/** The cards of `ids` that are on the page. */
const linked = (ids) => ids.split(" ").map(cardOf).filter(Boolean);

/** Whether a card can still hold others up. A dropped step has no card, only its link. */
const isUnfinished = (card) => card.matches(".card:not(.done)");

/** Marks the cards, and the folds that hide any of them. */
function markAll(cards, name) {
  for (const card of cards) {
    card.classList.add(name);
    card.closest("details")?.classList.add("holds");
  }
}

/**
 * Moves each title of the graph along as it is scrolled sideways, so that no box stands under a
 * title out of sight. A title skips the arrows that pass it, and no box is ever beside it.
 */
function keepTitles() {
  const graph = document.querySelector(".graph");
  if (!graph) return;
  const left = graph.parentElement.scrollLeft;
  const end = graph.width.baseVal.value;
  const places = [...graph.querySelectorAll("[data-passed]")].map((head) => {
    const home = head.x.baseVal.value;
    const edges = [...head.firstElementChild.children].map((e) => e.getBoundingClientRect().right);
    const width = Math.max(...edges) - head.getBoundingClientRect().left;
    const arrows = head.dataset.passed.split(" ").filter(Boolean).map(Number);
    const start = Math.max(home, left);
    const isFree = (x) =>
      x >= start &&
      x + width <= end &&
      arrows.every((arrow) => arrow <= x - CLEAR || arrow >= x + width + CLEAR);
    return [head, ([start, ...arrows.map((arrow) => arrow + CLEAR)].find(isFree) ?? home) - home];
  });
  for (const [head, by] of places) head.setAttribute("transform", `translate(${by})`);
}

/** Moves the focus into a panel that opened, and back to its card, or its fold, when it closed. */
function followPanel() {
  const before = open;
  open = shown();
  if (open === before) return focus(document.activeElement);
  const card = cardOf(open ?? before);
  const place = card?.closest("details:not([open])")?.querySelector("summary") ?? card;
  place?.scrollIntoView({ block: "nearest", inline: "nearest" });
  const panel = document.querySelector("#panel");
  if (panel) panel.scrollTop = 0;
  focus(panel ?? place ?? document.querySelector("main"));
}

/** Focuses `element`, and once more after a Back, when the browser moves the focus to the body. */
function focus(element) {
  const now = () => element.focus({ preventScroll: true });
  now();
  window.navigation?.transition?.finished.then(now, () => {});
}

function closePanel(event) {
  if (event.key === "Escape" && !event.target.closest("select")) {
    document.querySelector("#panel .close")?.click();
  }
}

/** Leaves a click for a new tab or window to the browser: htmx 4.0.2 cancels it. */
function leaveToBrowser(event) {
  if (event.ctrlKey || event.metaKey || event.shiftKey) event.stopPropagation();
}

/** Leaves fields without a value out of the address, and restores history as links load. */
function configure(event) {
  const { ctx } = event.detail;
  if (ctx.request.headers["HX-History-Restore-Request"]) {
    ctx.swap = "outerMorph";
    ctx.selectOOB = "#views:outerMorph";
    makeAbortable(ctx.request);
  }
  const { body } = ctx.request;
  for (const [name, value] of [...body]) {
    if (value === "") body.delete(name);
  }
}

/** Lets a later click replace a history request: htmx 4.0.2 drops its way to abort one. */
function makeAbortable(request) {
  const replaced = new AbortController();
  request.signal = AbortSignal.any([request.signal, replaced.signal]);
  request.abort = () => replaced.abort();
}

/**
 * Reads the graph again when a swap has put HTML elements in it, which are not drawn: htmx 4.0.2
 * makes one for each SVG element it adds around a card that was already on the page. The focus
 * moves to the element that takes the place of the one that had it.
 */
function repairGraph() {
  const graph = document.querySelector(".graph");
  if (!graph) return;
  const around = [graph, ...graph.querySelectorAll(".band, .band > *")];
  if (around.every((element) => element instanceof SVGElement)) return;
  const place = graph.parentElement;
  const focused = graph.contains(document.activeElement) && document.activeElement.id;
  graph.outerHTML = graph.outerHTML;
  htmx.process(place);
  if (focused) focus(document.getElementById(focused));
}

function settle() {
  repairGraph();
  // A morph changes which option is the default, and a reset makes it the one shown.
  document.querySelector(".filters")?.reset();
  followPanel();
  mark();
  keepTitles();
}

if (open) cardOf(open)?.scrollIntoView({ block: "nearest", inline: "nearest" });

document.addEventListener("mouseover", mark);
document.addEventListener("focusin", mark);
// A scroll does not bubble.
document.addEventListener("scroll", keepTitles, { capture: true, passive: true });
document.addEventListener("focusout", mark);
document.addEventListener("click", leaveToBrowser, { capture: true });
document.addEventListener("keydown", closePanel);
document.addEventListener("htmx:config:request", configure);
document.addEventListener("htmx:after:swap", settle);
