let open = false;

/** Show a system file window, unless one is already open. Then this returns
 *  null, the same as when the user cancels. On Linux the app stays clickable
 *  behind a file window, so every extra click opened another one. */
export async function oneFileWindow<T>(
  show: () => Promise<T | null>,
): Promise<T | null> {
  if (open) return null;
  open = true;
  try {
    return await show();
  } finally {
    open = false;
  }
}
