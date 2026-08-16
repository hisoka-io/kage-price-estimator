const url = process.env.FEED_URL ?? "http://127.0.0.1:8081/feed";
const token = process.env.FEED_TOKEN;
const assets = process.argv.slice(2);
if (!token) {
  console.error("FEED_TOKEN is required");
  process.exit(1);
}

const res = await fetch(url, {
  method: "POST",
  headers: {
    authorization: `Bearer ${token}`,
    "content-type": "application/json",
  },
  body: JSON.stringify({
    assets: assets.length ? assets : ["ETH"],
  }),
});
if (!res.ok) {
  console.error(`${res.status}: ${await res.text()}`);
  process.exit(1);
}
console.error("subscribed");

const decoder = new TextDecoder();
for await (const chunk of res.body) {
  process.stdout.write(decoder.decode(chunk, { stream: true }));
}
