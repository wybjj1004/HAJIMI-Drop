import { _meta, app } from "../../../locales/zh-CN.json";

document.documentElement.lang = _meta.code;
document.title = app.name;
document.querySelector("h1")!.textContent = app.name;
document.querySelector("p")!.textContent = app.tagline;
