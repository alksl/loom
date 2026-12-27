// The one listener to `loom web` that every open page shares. A browser opens about six connections
// to a server, and a stream for each page would leave none to load pages with.

/** How long after losing the stream it is opened again, in milliseconds. */
const AGAIN = 1000;
const pages = new Set();
let news = { web: true };

function tell(change) {
  news = { ...news, ...change };
  for (const page of pages) page.postMessage(news);
}

function listen() {
  const stream = new EventSource("/events");
  stream.onmessage = ({ data }) => tell({ web: true, ...JSON.parse(data) });
  // A browser gives up for good on some errors and waits as it likes after others.
  stream.onerror = () => {
    stream.close();
    tell({ web: false });
    setTimeout(listen, AGAIN);
  };
}

onconnect = ({ ports: [page] }) => {
  pages.add(page);
  // A page says so when it leaves.
  page.onmessage = () => pages.delete(page);
  page.postMessage(news);
};

listen();
