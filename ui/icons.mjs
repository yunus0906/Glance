// Inline SVG icons for the main window, sourced from iconfont.cn.
//
// Collection: 君南B端基础图标库 (cid=49985, 圆角简约线性风格, 1099 icons),
// plus screenshot-2-line from the Remix Icon collection (cid=50344, Apache-2.0).
//   settings    41713122  settings-3-line
//   swap        41713033  arrow-left-right-line
//   capture     42194658  screenshot-2-line
//   speak       41712654  volume-up-line
//   checkCircle 41713050  checkbox-circle-line
//   closeCircle 41713054  close-circle-line
//
// Paths are normalised to a 24x24 viewBox with fill="currentColor", so the
// surrounding CSS color (and its hover / active states) drives the icon.

const ICONS = {
  settings: [
    "M12 8.25a3.75 3.75 0 1 0 0 7.5 3.75 3.75 0 0 0 0-7.5zM9.75 12a2.25 2.25 0 1 1 4.5 0 2.25 2.25 0 0 1-4.5 0z",
    "M12 2c-.552 0-1.094.045-1.623.131l-.65.106.022.658L9.75 3a3.25 3.25 0 0 1-4.824 2.844l-.575-.319-.392.529a9.98 9.98 0 0 0-1.325 2.435l-.201.537.465.335A3.245 3.245 0 0 1 4.25 12a3.245 3.245 0 0 1-1.352 2.639l-.465.335.2.537a9.981 9.981 0 0 0 1.326 2.436l.392.528.575-.32a3.25 3.25 0 0 1 4.823 2.95l-.021.658.65.106a10.066 10.066 0 0 0 3.245 0l.65-.106-.021-.658a3.25 3.25 0 0 1 4.822-2.95l.575.32.392-.529a9.977 9.977 0 0 0 1.325-2.436l.201-.536-.465-.335A3.245 3.245 0 0 1 19.75 12c0-1.086.532-2.047 1.352-2.639l.465-.335-.2-.537a9.98 9.98 0 0 0-1.326-2.435l-.392-.529-.575.32a3.25 3.25 0 0 1-4.822-2.95l.02-.658-.649-.106A10.064 10.064 0 0 0 12 2zM6.5 7.75a4.75 4.75 0 0 0 4.72-4.215 8.615 8.615 0 0 1 1.56 0 4.75 4.75 0 0 0 6.398 3.91c.219.345.414.706.582 1.081A4.738 4.738 0 0 0 18.25 12c0 1.372.582 2.607 1.51 3.474a8.48 8.48 0 0 1-.582 1.081 4.75 4.75 0 0 0-6.398 3.91 8.591 8.591 0 0 1-1.56 0 4.75 4.75 0 0 0-6.398-3.91 8.485 8.485 0 0 1-.582-1.081A4.738 4.738 0 0 0 5.75 12a4.738 4.738 0 0 0-1.51-3.474c.168-.375.363-.737.582-1.081A4.74 4.74 0 0 0 6.5 7.75z"
  ],
  swap: [
    "M20 8.75a.75.75 0 0 0 0-1.5H5.81l2.22-2.22a.75.75 0 1 0-1.06-1.06L2.94 8l4.03 4.03a.75.75 0 0 0 1.06-1.06L5.81 8.75H20z",
    "M4 16.75a.75.75 0 0 1 0-1.5h14.19l-2.22-2.22a.75.75 0 1 1 1.06-1.06L21.06 16l-4.03 4.03a.75.75 0 1 1-1.06-1.06l2.22-2.22H4z"
  ],
  capture: [
    "M3 3h2v2H3V3zm4 0h2v2H7V3zm4 0h2v2h-2V3zm4 0h2v2h-2V3zm4 0h2v2h-2V3zm0 4h2v2h-2V7zM3 19h2v2H3v-2zm0-4h2v2H3v-2zm0-4h2v2H3v-2zm0-4h2v2H3V7zm7.667 4l1.036-1.555A1 1 0 0 1 12.535 9h2.93a1 1 0 0 1 .832.445L17.333 11H20a1 1 0 0 1 1 1v8a1 1 0 0 1-1 1H8a1 1 0 0 1-1-1v-8a1 1 0 0 1 1-1h2.667zM9 19h10v-6h-2.737l-1.333-2h-1.86l-1.333 2H9v6zm5-1a2 2 0 1 1 0-4 2 2 0 0 1 0 4z"
  ],
  speak: [
    "M11.735 4.454A.76.76 0 0 1 13 5.022v13.956a.76.76 0 0 1-1.265.568l-4.2-3.733a.25.25 0 0 0-.165-.063H3.75A1.75 1.75 0 0 1 2 14v-4c0-.967.784-1.75 1.75-1.75h3.62a.25.25 0 0 0 .166-.063l4.2-3.733zM11.5 6.67L8.532 9.308a1.75 1.75 0 0 1-1.162.442H3.75a.25.25 0 0 0-.25.25v4c0 .138.112.25.25.25h3.62c.428 0 .842.157 1.162.442L11.5 17.33V6.67z",
    "M17.833 5.106a.75.75 0 0 1 1.061 0 9.748 9.748 0 0 1 0 13.788.75.75 0 0 1-1.06-1.06 8.25 8.25 0 0 0 0-11.668.75.75 0 0 1 0-1.06z",
    "M16.066 7.934a.75.75 0 0 0-1.06 1.06 4.25 4.25 0 0 1 0 6.011.75.75 0 0 0 1.06 1.06 5.75 5.75 0 0 0 0-8.131z"
  ],
  checkCircle: [
    "M17.53 9.53a.75.75 0 0 0-1.06-1.06L10 14.94l-3.47-3.47a.75.75 0 0 0-1.06 1.06l3.929 3.93a.85.85 0 0 0 1.202 0l6.93-6.93z",
    "M12 2C6.477 2 2 6.477 2 12s4.477 10 10 10 10-4.477 10-10S17.523 2 12 2zM3.5 12a8.5 8.5 0 1 1 17 0 8.5 8.5 0 0 1-17 0z"
  ],
  closeCircle: [
    "M9.53 8.47a.75.75 0 0 0-1.06 1.06L10.94 12l-2.47 2.47a.75.75 0 1 0 1.06 1.06L12 13.06l2.47 2.47a.75.75 0 1 0 1.06-1.06L13.06 12l2.47-2.47a.75.75 0 0 0-1.06-1.06L12 10.94 9.53 8.47z",
    "M12 2C6.477 2 2 6.477 2 12s4.477 10 10 10 10-4.477 10-10S17.523 2 12 2zM3.5 12a8.5 8.5 0 1 1 17 0 8.5 8.5 0 0 1-17 0z"
  ]
};

// The outer and inner sound waves get their own classes so the speaking state
// can pulse them without touching the speaker body.
const PATH_CLASSES = {
  speak: { 1: "tts-wave tts-wave-outer", 2: "tts-wave tts-wave-inner" }
};

export const ICON_NAMES = Object.freeze(Object.keys(ICONS));

export function icon(name) {
  const paths = ICONS[name];
  if (!paths) throw new Error(`unknown icon: ${name}`);
  const classes = PATH_CLASSES[name] || {};
  const body = paths
    .map((d, index) => `<path${classes[index] ? ` class="${classes[index]}"` : ""} d="${d}"/>`)
    .join("");
  return `<svg class="ui-icon ui-icon-${name}" viewBox="0 0 24 24" width="1em" height="1em" fill="currentColor" aria-hidden="true" focusable="false">${body}</svg>`;
}
