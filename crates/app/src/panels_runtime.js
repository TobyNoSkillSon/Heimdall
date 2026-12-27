(function(){
"use strict";
// Runs before anything of the page (the host's policy lets no other script run). It keeps the transport it finds
// now, posts only for trusted clicks and changes, and keeps a confirmation's token to itself.
var C = window.__HEIMDALL_PANEL || {};
var T = window.heimdall, SEND = T && typeof T.send === "function" ? T.send : null;
// The question's token stays here; the page keeps only its words (the phone places the bar by them).
var ASK = C.confirm ? {token: C.confirm.token, label: C.confirm.label} : null;
if (C.confirm) C.confirm = {label: C.confirm.label};
(function(){ var s = document.currentScript; if (!s) return; var c = s.previousElementSibling; if (c && c.tagName === "SCRIPT") c.remove(); s.remove(); })();
var L = {};
var n = 0;
var rev = C.rev, content = C.content_rev;
function send(a, v, l){ try { if (SEND) SEND.call(T, a, v, l); } catch (e) {} }
function rid(){ n += 1; return (C.id || "p") + "-" + rev + "-" + Date.now().toString(36) + "-" + n + "-" + Math.random().toString(36).slice(2, 8); }
function emit(k, d){ (L[k] || []).forEach(function(f){ try { f(d); } catch (e) {} }); }
// A text field being typed in keeps its draft and caret; every other field (a focused tick or pick included) shows
// the shared state.
function typing(el){
  if (document.activeElement !== el) return false;
  if (el.tagName === "TEXTAREA" || el.isContentEditable) return true;
  return el.tagName === "INPUT" && ["checkbox", "radio", "button", "submit", "reset", "range", "color", "file", "image"].indexOf(el.type) < 0;
}
function fill(){
  var s = state;
  document.querySelectorAll("[data-heimdall-input]").forEach(function(el){
    var k = el.getAttribute("data-heimdall-input");
    if (!(k in s) || typing(el)) return;
    if (el.type === "checkbox") el.checked = !!s[k];
    else if (el.type === "radio") el.checked = String(s[k]) === el.value;
    else el.value = s[k];
  });
}
function textNode(words){
  var w = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT, null), t, low = words.toLowerCase();
  while ((t = w.nextNode())) {
    if (t.nodeValue.toLowerCase().indexOf(low) < 0 || getComputedStyle(t.parentElement).visibility !== "visible") continue;
    var range = document.createRange();
    range.selectNodeContents(t);
    for (var rect of range.getClientRects()) if (rect.width && rect.height) return t.parentElement;
  }
  return null;
}
function go(a){
  if (!a) return;
  if (a.indexOf("fraction:") === 0) {
    var f = parseFloat(a.slice(9)) || 0, h = document.documentElement.scrollHeight - window.innerHeight;
    window.scrollTo(0, Math.max(0, h * f)); return;
  }
  var el = a.charAt(0) === "#" ? document.getElementById(a.slice(1)) : a.indexOf("text:") === 0 ? textNode(a.slice(5)) : null;
  if (el) el.scrollIntoView({block: "start"});
}
function act(action, value, label){
  var r = rid();
  send("panel.act", {panel: C.id, rev: rev, action: action, value: value === undefined ? null : value, label: label == null ? null : label, request_id: r}, label);
  return r;
}
// The bar's buttons carry no token and answer only the user's own tap. Without the transport from document start the
// yes is not offered (fail closed); the question still shows, and Cancel or the other device can answer it.
function bar(c){
  var old = document.getElementById("__heimdall_confirm"); if (old) old.remove();
  if (!c) return;
  var footer = document.createElement("div");
  footer.id = "__heimdall_confirm";
  footer.style.cssText = "position:fixed;left:0;right:0;bottom:0;display:flex;flex-wrap:wrap;justify-content:flex-end;gap:10px;align-items:center;padding:14px 18px;background:#1c1c1e;color:#f2f2f7;font:17px -apple-system,system-ui,sans-serif;z-index:2147483647;border-top:1px solid #2c2c2e";
  var t = document.createElement("span");
  t.style.cssText = "flex:1 1 auto;min-width:0;overflow-wrap:anywhere;white-space:normal;text-wrap:balance";
  // Give unspaced action names a natural break without changing the label.
  (c.label + "?").split(/(?=[A-Z][a-z])/).forEach(function(part, i){
    if (i) t.appendChild(document.createElement("wbr"));
    t.appendChild(document.createTextNode(part));
  });
  var d = document.createElement("div");
  d.style.cssText = "display:flex;flex:none;gap:10px;white-space:nowrap";
  function button(words, style, action){
    var b = document.createElement("button"); b.textContent = words; b.setAttribute("style", style);
    b.addEventListener("click", function(e){
      e.preventDefault(); e.stopPropagation();
      if (!e.isTrusted || b.hasAttribute("data-busy")) return;
      b.setAttribute("data-busy", "");
      act(action + c.token, null, words);
    }, true);
    return b;
  }
  footer.appendChild(t);
  footer.appendChild(d);
  d.appendChild(button("Cancel", "font:inherit;font-size:16px;color:#f2f2f7;background:#2c2c2e;border:0;border-radius:9px;padding:8px 14px", "cancel:"));
  if (SEND) d.appendChild(button("Do it", "font:inherit;font-size:16px;color:#fff;background:#0a84ff;border:0;border-radius:9px;padding:8px 14px", "confirm:"));
  document.body.appendChild(footer);
  var padding = parseFloat(getComputedStyle(document.body).paddingBottom);
  function reserve(){
    document.body.style.paddingBottom = Math.max(padding, footer.offsetHeight + 12) + "px";
  }
  reserve();
  new ResizeObserver(reserve).observe(footer);
}
var state = C.state || {};
var P = {
  id: C.id, contract: C.contract,
  get state(){ return state; },
  get rev(){ return rev; },
  get content_rev(){ return content; },
  on: function(k, f){ if (typeof f === "function") (L[k] = L[k] || []).push(f); },
  // The phone app calls this for panel_scroll and panel_result, with a new state when it keeps the page, and with a
  // newer revision ("revision": {rev, content_rev, state}) that it may take in place: false when the page itself
  // changed, and the caller loads that revision's page instead.
  apply: function(kind, data){
    if (kind === "revision") {
      if (!data || typeof data.rev !== "number" || data.content_rev !== content) return false;
      // An older or the same revision (late or repeated) changes nothing.
      if (data.rev <= rev) return true;
      rev = data.rev;
      if (data.state && typeof data.state === "object") { state = data.state; fill(); }
      emit("revision", data);
      return true;
    }
    if (kind === "scroll") go(data && data.anchor);
    if (kind === "state" && data && typeof data === "object") { state = data; fill(); }
    if (kind === "result" && data) document.querySelectorAll("[data-busy]").forEach(function(b){ b.removeAttribute("data-busy"); });
    emit(kind, data);
    return true;
  }
};
Object.defineProperty(window, "heimdallPanel", {value: Object.freeze(P), writable: false, configurable: false});
document.addEventListener("click", function(e){
  var t = e.target && e.target.closest ? e.target.closest("[data-heimdall-action]") : null;
  if (!t) return;
  e.preventDefault();
  if (!e.isTrusted || t.hasAttribute("data-busy")) return;
  t.setAttribute("data-busy", "");
  setTimeout(function(){ t.removeAttribute("data-busy"); }, 4000);
  var v = t.getAttribute("data-value");
  act(t.getAttribute("data-heimdall-action"), v, (t.textContent || "").trim().slice(0, 40));
}, true);
// A tick or pick counts only when the user's own tap, key or VoiceOver press clicked it. WebKit marks the change trusted
// even when a script clicked the box (box.click()) or its label (the label passes on a trusted click), so the runtime
// judges the click behind the change. It hears every click first (window, capture, set up before the page), and a
// script's click anywhere vetoes the box click it sets off until his next own press or the next task.
var pressed = null, scripted = false;
function toggle(el){ return !!el && el.tagName === "INPUT" && (el.type === "checkbox" || el.type === "radio"); }
["pointerdown", "mousedown", "touchstart", "keydown"].forEach(function(k){
  window.addEventListener(k, function(e){ if (e.isTrusted) scripted = false; }, true);
});
window.addEventListener("click", function(e){
  if (toggle(e.target)) { pressed = {el: e.target, own: e.isTrusted && !scripted}; scripted = false; return; }
  scripted = !e.isTrusted;
  if (scripted) setTimeout(function(){ scripted = false; }, 0);
}, true);
document.addEventListener("change", function(e){
  var t = e.target && e.target.closest ? e.target.closest("[data-heimdall-input]") : null;
  if (!t || !e.isTrusted) return;
  if (toggle(e.target)) { var p = pressed; pressed = null; if (!p || p.el !== e.target || !p.own) return; }
  var k = t.getAttribute("data-heimdall-input"), ch = {};
  ch[k] = t.type === "checkbox" ? t.checked : t.value;
  state[k] = ch[k];
  send("panel.input", {panel: C.id, rev: rev, change: ch});
  emit("input", ch);
}, true);
function ready(){ fill(); bar(ASK); if (C.anchor) go(C.anchor); }
if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", ready, {once: true}); else ready();
})();
