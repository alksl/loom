// Keeps an open page up to date. The page carries the version of the vault it was made from, and
// fetches itself again when it hears of another. What the user does goes first: an update waits for
// it, and one that is on its way when the user acts is dropped.

/** How often to look whether what an update waits for is over, in milliseconds. */
const LOOK = 250;
/** How long something is wrong, and how long an update waits, before the page says so. */
const PATIENCE = 2000;
const LONG_WAIT = 4000;
/** The pause after an update that failed. */
const PAUSE = 2000;
const UNREACHABLE = "loom web cannot be reached";
const WAITING = "Changes are waiting while ";

const line = document.querySelector("#news");
const main = () => document.querySelector("main");
/** The last news: whether `loom web` and loomd are there, and the version of the vault. */
let news = {};
/** The version of the news that the page has caught up with. */
let caughtUp;
/** When the page was last known to show the vault as it was. */
let asOf = new Date();
/** The answer the page shows, when an update put it there. */
let shown;
/** The update on its way. */
let update;
/** The requests of the user that are on their way. */
const requests = new Set();
let isHeld = false;
/** Why the last answer did not come. */
let failure;
let timer;
let sayTimer;
/** What was last found to keep the page from being up to date, and since when. */
let trouble;
let since;

const isCurrent = () => [main().dataset.version, caughtUp].includes(news.version);

/** What the user is doing that an update would disturb. */
function inTheWay() {
  if (isHeld) return "the mouse button is held down";
  if (CSS.supports("selector(:open)") && document.querySelector("select:open")) {
    return "a list is open";
  }
  if (!getSelection().isCollapsed) return "text is selected";
}

/** Updates the page if it is out of date and nothing is in the way, or looks again later. */
function check() {
  clearTimeout(timer);
  const isOutdated = news.web && news.loomd && !isCurrent();
  if (isOutdated && !document.hidden && !requests.size && !update) {
    if (inTheWay()) timer = setTimeout(check, LOOK);
    else fetchPage();
  }
  say();
}

async function fetchPage() {
  const mine = new AbortController();
  const { version } = news;
  const address = location.href;
  update = mine;
  const answer = await ask(address, mine.signal);
  // A click, a filter or a Back came first.
  if (update !== mine) return;
  update = undefined;
  if (answer.failure) return fail(answer.failure);
  if (inTheWay() || location.href !== address) return check();
  await show(answer.text);
  caughtUp = version;
  loaded();
  check();
}

/** The page at `address`, or why there is none. A page that is gone says so itself. */
async function ask(address, signal) {
  try {
    const response = await fetch(address, { signal });
    if (response.ok || response.status === 404) return { text: await response.text() };
    return {
      failure: response.status === 503 ? "loomd cannot be reached" : "This page cannot be updated",
    };
  } catch {
    return { failure: UNREACHABLE };
  }
}

/** Puts an answer in the page, unless only its version is new. */
async function show(text) {
  const version = /data-version="([^"]*)"/.exec(text)[1];
  const content = text.replace(version, "");
  if (content === shown) {
    main().dataset.version = version;
    return;
  }
  const focused = document.activeElement;
  await htmx.swap({
    text,
    sourceElement: main(),
    target: main(),
    select: "main",
    selectOOB: "#views:outerMorph",
    swap: "outerMorph show:none",
  });
  shown = content;
  if (document.activeElement !== focused) keepFocus(focused);
}

/** Moves the focus to what took the place of the element that had it. */
function keepFocus(focused) {
  const same = focused.isConnected ? focused : document.getElementById(focused.id);
  (same ?? main()).focus({ preventScroll: true });
}

/** Notes that the page has just been loaded, by an update or by the user. */
function loaded() {
  failure = undefined;
  asOf = new Date();
}

function fail(reason) {
  failure = reason;
  say();
  timer = setTimeout(check, PAUSE);
}

/** What keeps the page from being up to date, if anything. */
function problem() {
  if (news.web === false) return UNREACHABLE;
  if (news.loomd === false) return "loomd cannot be reached";
  if (failure) return failure;
  if (isCurrent()) return;
  const reason = inTheWay();
  if (reason) return WAITING + reason;
  // It is catching up, and what the line says holds until it has.
  if (line.textContent) return trouble;
}

/** Says in the header what keeps the page from being up to date, once it has lasted a while. */
function say() {
  clearTimeout(sayTimer);
  const reason = problem();
  if (reason !== trouble) {
    trouble = reason;
    since = Date.now();
  }
  if (!reason) {
    line.textContent = "";
    return;
  }
  const isWaiting = reason.startsWith(WAITING);
  const left = since + (isWaiting ? LONG_WAIT : PATIENCE) - Date.now();
  if (left > 0 && !line.textContent) {
    sayTimer = setTimeout(say, left);
    return;
  }
  const time = asOf.toLocaleTimeString([], { timeStyle: "short" });
  line.classList.toggle("lost", !isWaiting);
  const text = `${reason}. This page is from ${time}.`;
  if (line.textContent !== text) line.textContent = text;
}

/** Says it without waiting to see whether it lasts. */
function sayNow() {
  say();
  since = 0;
  say();
}

/** Hears the news from the worker that all pages share. */
function listen() {
  const { port } = new SharedWorker("/static/news.js");
  port.onmessage = ({ data }) => {
    if (isCurrent() && news.web && news.loomd) asOf = new Date();
    news = data;
    check();
  };
  addEventListener("pagehide", () => port.postMessage("leaving"), { once: true });
}

/** Lets a request of the user go first. */
function giveWay({ detail }) {
  requests.add(detail.ctx);
  update?.abort();
  update = undefined;
}

function resume({ detail }) {
  requests.delete(detail.ctx);
  check();
}

/** Forgets what is known of the page that a request of the user has replaced. */
function startAnew({ detail }) {
  if (!detail.ctx.request) return;
  shown = undefined;
  caughtUp = undefined;
  loaded();
}

/** Stays on the page when a request of the user gets no answer, and says why at once. */
function stay({ detail: { ctx } }) {
  if (!ctx) return;
  // Something else than the connection failed, so let the browser load the page.
  if (ctx.response) return location.assign(ctx.request.action);
  // A Back has changed the address already, so the page is out of date whatever the version.
  main().dataset.version = "";
  caughtUp = undefined;
  document.querySelector(".filters")?.reset();
  fail(UNREACHABLE);
  sayNow();
}

/** Does the same for a link that the browser follows itself, when there is no answer to expect. */
function keepPage(event) {
  const link = event.target.closest("a");
  if (event.defaultPrevented || news.web !== false || link?.origin !== location.origin) return;
  event.preventDefault();
  sayNow();
}

const hold = (held) => () => {
  isHeld = held;
};

listen();
addEventListener("pageshow", ({ persisted }) => persisted && listen());
document.addEventListener("visibilitychange", check);
document.addEventListener("pointerdown", hold(true), { capture: true });
// A drag that starts cancels the pointer.
for (const over of ["pointerup", "pointercancel"]) {
  document.addEventListener(over, hold(false), { capture: true });
}
// A release can go unheard, as outside the window or on a scrollbar.
document.addEventListener("pointermove", ({ buttons }) => {
  if (!buttons) isHeld = false;
});
document.addEventListener("click", keepPage);
document.addEventListener("htmx:before:request", giveWay);
document.addEventListener("htmx:after:swap", startAnew);
document.addEventListener("htmx:error", stay);
document.addEventListener("htmx:finally:request", resume);
