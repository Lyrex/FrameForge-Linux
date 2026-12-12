export function deferredWrite<T>(write: (value: T) => void, delay: number) {
  let pending: { value: T } | null = null;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const flush = () => {
    clearTimeout(timer);
    if (!pending) return;
    const { value } = pending;
    pending = null;
    write(value);
  };
  return {
    later(value: T) {
      pending = { value };
      clearTimeout(timer);
      timer = setTimeout(flush, delay);
    },
    now(value: T) {
      pending = { value };
      flush();
    },
    flush,
  };
}
