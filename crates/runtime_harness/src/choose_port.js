const { serve } = Bun;
Bun.serve = (options) => {
  Bun.serve = serve;
  delete process.env.BUN_INSPECT_PRELOAD;
  return serve({ ...options, port: Number(process.env.MYCELIUM_RUNTIME_PORT) });
};
