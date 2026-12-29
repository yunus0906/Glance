export function createSettingsSaver(write) {
  let queue = Promise.resolve();
  let latest = null;

  return function save(settings) {
    const snapshot = JSON.stringify(settings);
    if (latest?.snapshot === snapshot) return latest.promise;

    const promise = queue.then(() => write(JSON.parse(snapshot)));
    latest = { snapshot, promise };
    queue = promise.catch(() => {
      if (latest.promise === promise) latest = null;
    });
    return promise;
  };
}
