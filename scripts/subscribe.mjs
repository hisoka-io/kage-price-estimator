// Subscribe to the /feed SSE stream. Usage:
//   npm i ethers
//   node scripts/subscribe.mjs ETH LINK        # assets to follow (default ETH)
// Signs with PRIVATE_KEY from the env, or a throwaway random wallet
// (fine while feed_allowed_addresses is empty).
import { Wallet } from "ethers";

const url = process.env.FEED_URL ?? "http://127.0.0.1:8081/feed";
const assets = process.argv.slice(2);
const wallet = process.env.PRIVATE_KEY
  ? new Wallet(process.env.PRIVATE_KEY)
  : Wallet.createRandom();

const message = `kage-feed:${Math.floor(Date.now() / 1000)}`;
const signature = await wallet.signMessage(message);

const res = await fetch(url, {
  method: "POST",
  headers: { "content-type": "application/json" },
  body: JSON.stringify({
    address: wallet.address,
    message,
    signature,
    assets: assets.length ? assets : ["ETH"],
  }),
});
if (!res.ok) {
  console.error(`${res.status}: ${await res.text()}`);
  process.exit(1);
}
console.error(`subscribed as ${wallet.address}`);

const decoder = new TextDecoder();
for await (const chunk of res.body) {
  process.stdout.write(decoder.decode(chunk, { stream: true }));
}
