import { open } from "@tauri-apps/plugin-dialog";

export async function pickFilesToAdd(): Promise<string[] | null> {
  const selected = await open({
    multiple: true,
    filters: [
      { name: "可执行文件", extensions: ["exe", "bat", "cmd", "ps1"] },
      { name: "图片文件", extensions: ["png", "jpg", "jpeg", "webp", "bmp", "gif", "ico", "svg", "tif", "tiff", "avif", "heic", "heif"] },
      { name: "音频文件", extensions: ["aac", "ape", "aiff", "aif", "afc", "aifc", "mp3", "mp2", "mp1", "wav", "wave", "wv", "opus", "flac", "ogg", "m4a", "m4b", "m4p", "m4r", "mpc", "mpp", "spx"] },
      { name: "视频文件", extensions: ["mp4", "m4v", "mkv", "avi", "mov", "wmv", "flv", "webm", "mpg", "mpeg", "mpe", "m2v", "3gp", "3g2", "mts", "m2ts", "vob", "rm", "rmvb", "asf", "divx", "ogv", "f4v", "mxf"] },
      { name: "文本文件", extensions: ["txt", "md", "markdown", "json", "jsonc", "yaml", "yml", "toml", "ini", "cfg", "conf", "log", "csv", "tsv", "xml", "info", "nfo"] },
      { name: "所有文件", extensions: ["*"] },
    ],
  });
  if (!selected) return null;
  return Array.isArray(selected) ? selected : [selected];
}

export async function pickFoldersToAdd(): Promise<string[] | null> {
  const selected = await open({ directory: true, multiple: true });
  if (!selected) return null;
  return Array.isArray(selected) ? selected : [selected];
}

/** 失效对象「在选定文件夹中找回」的范围选择（可多选）。 */
export async function pickRelocateRoots(): Promise<string[] | null> {
  const selected = await open({ title: "选择要在其中找回失效对象的文件夹", directory: true, multiple: true });
  if (!selected) return null;
  const list = Array.isArray(selected) ? selected : [selected];
  return list.length > 0 ? list : null;
}

export async function pickFolderToLink(): Promise<string | null> {
  const selected = await open({ directory: true, multiple: false });
  return typeof selected === "string" ? selected : null;
}

/** 重新绑定单个对象的目标文件或文件夹（单选）。 */
export async function pickRebindTarget(isFolder: boolean): Promise<string | null> {
  const selected = await open({
    title: isFolder ? "选择要重新绑定的文件夹" : "选择要重新绑定的文件",
    directory: isFolder,
    multiple: false,
  });
  return typeof selected === "string" ? selected : null;
}
