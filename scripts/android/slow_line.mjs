// slow_line.mjs <port> <port behind it>
//
// Passes on what reaches a port of this machine, 100 ms late and 200 KB a second, each way.
// Expects Node 22.
import net from "node:net";

const [port, behind] = process.argv.slice(2).map(Number);
if (!port || !behind) {
  console.error("slow_line.mjs <port> <port behind it>");
  process.exit(2);
}

const DELAY_MS = 100;
const BYTES_PER_SECOND = 200_000;
const MOST_WAITING_MS = 500;

const passOn = (from, to) => {
  let freeAt = 0;
  from.on("data", (data) => {
    const now = Date.now();
    freeAt = Math.max(freeAt, now) + (data.length / BYTES_PER_SECOND) * 1000;
    if (freeAt - now > MOST_WAITING_MS) {
      from.pause();
      setTimeout(() => from.resume(), freeAt - now - MOST_WAITING_MS / 2);
    }

    setTimeout(() => to.writable && to.write(data), freeAt - now + DELAY_MS);
  });
  from.on("close", () => setTimeout(() => to.destroy(), 1000));
  from.on("error", () => {});
};

net
  .createServer((near) => {
    const far = net.connect(behind, "127.0.0.1");
    passOn(near, far);
    passOn(far, near);
  })
  .listen(port, "127.0.0.1");
