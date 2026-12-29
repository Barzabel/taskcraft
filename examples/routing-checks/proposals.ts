// Independent assertions for the reviewed TypeScript fragments in routing-cases.json.
function selectRoot(conversationsDir: string | undefined) {
  let reads = 0;
  const env = "fallback";
  function readDir(value: string) {
    reads++;
    return value;
  }
  const root = conversationsDir ?? readDir(env);
  return { root, reads };
}

function denied(code: unknown): boolean {
  if (code === 'EACCES' || code === 'EPERM') return true;
  return false;
}

const roots = [
  ["", "", 0],
  ["chosen", "chosen", 0],
  [undefined, "fallback", 1],
] as const;
for (const [input, expected, count] of roots) {
  const { root, reads } = selectRoot(input);
  if (root !== expected || reads !== count) throw Error("route-10");
}

for (const code of ["EACCES", "EPERM"]) {
  if (!denied(code)) throw Error("route-22 missing code");
}
for (const code of ["EIO", "eperm", 1, null, undefined, { toString: () => "EPERM" }]) {
  if (denied(code)) throw Error("route-22 false match");
}
