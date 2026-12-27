//! What a click on the viewer's drag handle puts on the clipboard (`mac/share.rs`), with the clipboard behind a trait so
//! a test hands it a fake one.
//!
//! Bug note 2026-12-02T11-09-23 (Toby, 2 Dec 11:09: "copy the report to my clipboard, the button on the island doesn't
//! work"): a click whose build answered nothing, or whose build was lost, left the clipboard as it was, with no line in
//! the log. His 21 Nov rule: the button puts the whole report on the clipboard, ready to paste into a chat. Now the
//! self-contained copy goes when it was made, the file itself when the copy could not be made, and nothing only when
//! the file may not be shared, or when he copied something else while the copy was made; every click says which.
//!
//! Bug note 2026-12-07T15-36-29 (Toby, 7 Dec 15:36: "Napraw to, żeby to rzeczywiście skopiowało cały dokument do
//! clipboarda."): a file URL pastes as nothing usable into a chat or a text field. A click now copies the document as
//! it is drawn: rich text (HTML, and RTF made from it) with headings, lists, links and the words a script drew, plus a
//! plain-text fallback, read from the viewer's rendered page (`EXTRACT_JS`) or its text view. The file goes only
//! when the rendered text could not be read; a drag still hands over the file.

use std::path::{Path, PathBuf};

/// The document as it is drawn, ready to paste.
#[derive(Debug, Clone, PartialEq)]
pub struct Document {
    /// A whole HTML document: the page's structure (headings, lists, tables, links, emphasis), no scripts or styles.
    pub html: String,
    /// The same words as plain text, links written out after their text.
    pub text: String,
}

/// The clipboard a click writes to: the general pasteboard in the app, a fake in tests.
pub trait Clipboard {
    /// Bumped by every write, his own included.
    fn change_count(&self) -> isize;
    /// The file alone on the clipboard, as Finder's Copy puts it there.
    fn put_file(&self, path: &Path);
    /// The document alone on the clipboard, as one item: HTML, rich text and plain text (no file URL beside it: some
    /// apps paste the file instead of the words when one is there).
    fn put_document(&self, doc: &Document);
}

/// What the click found to hand over.
#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    /// The document's rendered text.
    Document(Document),
    /// The copy to hand over (the self-contained page, or the file as it is): when the rendered text could not be read.
    Made(PathBuf),
    /// The file may not be shared (`share::shareable_at`'s `PermissionDenied`, `share::refuses`): nothing goes.
    Refused,
    /// The build ended without an answer (its thread died).
    Lost,
}

/// What the click did.
#[derive(Debug, Clone, PartialEq)]
pub enum Copied {
    /// The rendered document went, this many characters of plain text.
    Document { chars: usize },
    Put(PathBuf),
    Refused,
    /// He put something else on the clipboard while the copy was made: his copy stays.
    HisOwnSince,
}

/// Puts the answer on `cb`. `asked_at` is the clipboard's change count when the click waited for an answer (`None`:
/// the answer was there at the click).
pub fn deliver(cb: &dyn Clipboard, answer: Answer, original: &Path, asked_at: Option<isize>) -> Copied {
    if asked_at.is_some_and(|before| cb.change_count() != before) {
        return Copied::HisOwnSince;
    }
    let path = match answer {
        Answer::Document(d) if !d.text.trim().is_empty() => {
            cb.put_document(&d);
            return Copied::Document { chars: d.text.chars().count() };
        }
        Answer::Made(p) if p.exists() => p,
        // A copy swept away meanwhile, an empty read or no answer: the file itself, which is what the button promises.
        Answer::Document(_) | Answer::Made(_) | Answer::Lost => original.to_path_buf(),
        Answer::Refused => return Copied::Refused,
    };
    cb.put_file(&path);
    Copied::Put(path)
}

/// The log line for a click (`share:` lines, so the next "it doesn't work" can be read back).
pub fn line(original: &Path, c: &Copied) -> String {
    match c {
        Copied::Document { chars } => format!("share: copied {} as its rendered text ({chars} characters; HTML, rich text and plain text)", original.display()),
        Copied::Put(p) if p == original => format!("share: copied {} as it is", original.display()),
        Copied::Put(p) => format!("share: copied {} as {}", original.display(), p.display()),
        Copied::Refused => format!("share: {} may not be shared; the clipboard is left as it was", original.display()),
        Copied::HisOwnSince => format!("share: {}: something else was copied while its copy was made; that stays", original.display()),
    }
}

/// The page's answer to `EXTRACT_JS` (a JSON string) as a document; `None` for anything else or no words at all.
pub fn document_from_reply(reply: &str) -> Option<Document> {
    let v: serde_json::Value = serde_json::from_str(reply).ok()?;
    let text = v.get("text")?.as_str()?.trim().to_owned();
    if text.is_empty() {
        return None;
    }
    let html = v.get("html").and_then(|h| h.as_str()).filter(|h| !h.trim().is_empty()).map(str::to_owned).unwrap_or_else(|| html_of_text(&text));
    Some(Document { html, text })
}

/// Plain text as an HTML document (paragraphs at blank lines, line breaks kept): a text viewer's fallback.
pub fn html_of_text(text: &str) -> String {
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let body: String = text
        .split("\n\n")
        .filter(|p| !p.trim().is_empty())
        .map(|p| format!("<p>{}</p>", esc(p.trim_matches('\n')).replace('\n', "<br>")))
        .collect();
    format!("<!doctype html><html><head><meta charset=\"utf-8\"></head><body>{body}</body></html>")
}

/// The HTML without its `<img>` tags (their alt text stays), for AppKit's HTML reader that makes the RTF: it would load
/// each picture, from the web too, while the click waits.
pub fn without_images(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(i) = find_ascii_ci(rest, "<img") {
        let after = rest[i + 4..].chars().next();
        if after.is_some_and(|c| !(c.is_ascii_whitespace() || c == '>' || c == '/')) {
            out.push_str(&rest[..i + 4]);
            rest = &rest[i + 4..];
            continue;
        }
        out.push_str(&rest[..i]);
        let tag_end = rest[i..].find('>').map(|j| i + j + 1).unwrap_or(rest.len());
        let tag = &rest[i..tag_end];
        if let Some(alt) = attr(tag, "alt").filter(|a| !a.is_empty()) {
            out.push_str(&alt);
        }
        rest = &rest[tag_end..];
    }
    out.push_str(rest);
    out
}

fn find_ascii_ci(hay: &str, needle: &str) -> Option<usize> {
    let (h, n) = (hay.as_bytes(), needle.as_bytes());
    (0..h.len().saturating_sub(n.len() - 1)).find(|&i| h[i..i + n.len()].eq_ignore_ascii_case(n))
}

/// A double-quoted attribute's value in one tag, as `EXTRACT_JS` writes them (already escaped).
fn attr(tag: &str, name: &str) -> Option<String> {
    let key = format!(" {name}=\"");
    let i = find_ascii_ci(tag, &key)? + key.len();
    let j = tag[i..].find('"')?;
    Some(tag[i..i + j].to_owned())
}

/// Run in the viewer's page when the copy button is clicked: the document as it is drawn now, scripts' work included,
/// as `JSON.stringify({html, text, title})`.
///
/// One walk over the live page, reading each element's computed style: what is not drawn (`display: none`,
/// `visibility: hidden`) and what is not words (scripts, styles, forms, canvases, media) is left out; headings, lists,
/// tables, links (made absolute), emphasis and pictures with their alt text keep their tags; any other element becomes
/// a `div` or `span` by how it is laid out, `strong`/`em` when drawn bold or italic. An inline SVG drawing gives its
/// words row by row as drawn (labels sorted by position, a label inside an SVG link keeps the link), so a chart's
/// names and numbers copy too. The plain text is made in the same walk: blocks on lines of their own, list items with
/// bullets or numbers, table cells separated by tabs, a link's address after its words.
pub const EXTRACT_JS: &str = r#"(()=>{
const SVG='http://www.w3.org/2000/svg';
const DROP=new Set(['SCRIPT','STYLE','NOSCRIPT','TEMPLATE','LINK','META','TITLE','HEAD','IFRAME','OBJECT','EMBED','CANVAS','VIDEO','AUDIO','SOURCE','TRACK','INPUT','SELECT','TEXTAREA','BUTTON','DIALOG','MAP']);
const KEEP=new Set(['H1','H2','H3','H4','H5','H6','P','UL','OL','LI','A','STRONG','B','EM','I','U','S','CODE','PRE','BLOCKQUOTE','TABLE','THEAD','TBODY','TFOOT','TR','TD','TH','CAPTION','BR','HR','DL','DT','DD','FIGURE','FIGCAPTION','SMALL','SUB','SUP','MARK','DETAILS','SUMMARY','KBD','Q','CITE','TIME','ABBR','DEL','INS']);
const NL='\n',PARA='\u0003',PRE_NL='\u0001',PRE_SP='\u0002';
const esc=s=>s.replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/>/g,'&gt;').replace(/"/g,'&quot;');
const here=location.href.split('#')[0];
const abs=h=>{if(!h)return null;try{const u=new URL(h,document.baseURI);if(!/^(https?|mailto|file|tel):$/.test(u.protocol))return null;if(u.href.split('#')[0]===here&&u.hash)return null;return u.href;}catch(e){return null;}};
const shown=cs=>cs.display!=='none'&&cs.visibility!=='hidden'&&cs.visibility!=='collapse';
const heavy=w=>(parseInt(w,10)||400)>=600;
function svgText(svg){
 const items=[];
 const runs=[];
 svg.querySelectorAll('text').forEach(t=>{
  const spans=[...t.querySelectorAll('tspan')].filter(s=>s.hasAttribute('x')||s.hasAttribute('y')||s.hasAttribute('dy'));
  if(spans.length)spans.forEach(s=>runs.push(s));else runs.push(t);
 });
 for(const r of runs){
  const cs=getComputedStyle(r);
  if(!shown(cs))continue;
  const s=(r.textContent||'').replace(/\s+/g,' ').trim();
  if(!s)continue;
  const b=r.getBoundingClientRect();
  if(b.width===0&&b.height===0)continue;
  const a=r.closest('a');
  let href=null;
  if(a&&svg.contains(a)){const h=a.href&&a.href.baseVal!==undefined?a.href.baseVal:a.getAttribute('href');href=abs(h||a.getAttributeNS('http://www.w3.org/1999/xlink','href'));}
  items.push({s,href,x:b.left,y:b.top+b.height/2,h:b.height});
 }
 items.sort((p,q)=>p.y-q.y||p.x-q.x);
 const rows=[];
 for(const it of items){
  const last=rows[rows.length-1];
  if(last&&Math.abs(it.y-last.y)<=Math.max(3,Math.min(it.h,last.h)*0.5))last.items.push(it);else rows.push({y:it.y,h:it.h,items:[it]});
 }
 let h='',t='';
 for(const row of rows){
  row.items.sort((p,q)=>p.x-q.x);
  h+='<div>'+row.items.map(i=>i.href?'<a href="'+esc(i.href)+'">'+esc(i.s)+'</a>':esc(i.s)).join(' · ')+'</div>';
  t+=NL+row.items.map(i=>i.href&&i.href!==i.s?i.s+' ('+i.href+')':i.s).join(' · ')+NL;
 }
 return rows.length?{h:'<div>'+h+'</div>',t:PARA+t+PARA}:{h:'',t:''};
}
function walk(n,ctx){
 if(n.nodeType===3){
  if(ctx.hidden)return{h:'',t:''};
  let s=n.nodeValue;
  if(ctx.pre)return{h:esc(s),t:s.replace(/\n/g,PRE_NL).replace(/ /g,PRE_SP)};
  s=s.replace(/\s+/g,' ');
  return{h:esc(s),t:s};
 }
 if(n.nodeType!==1)return{h:'',t:''};
 const tag=n.tagName.toUpperCase();
 if(DROP.has(tag))return{h:'',t:''};
 if(n.namespaceURI===SVG){return tag==='SVG'?svgText(n):{h:'',t:''};}
 const cs=getComputedStyle(n);
 if(cs.display==='none')return{h:'',t:''};
 const hidden=!shown(cs);
 if(tag==='BR')return hidden?{h:'',t:''}:{h:'<br>',t:NL};
 if(tag==='HR')return hidden?{h:'',t:''}:{h:'<hr>',t:PARA};
 if(tag==='IMG'){
  if(hidden)return{h:'',t:''};
  const alt=(n.getAttribute('alt')||'').trim();
  const src=n.currentSrc||n.src||'';
  if(/^(https?:|data:)/.test(src))return{h:'<img src="'+esc(src)+'" alt="'+esc(alt)+'">',t:alt};
  return alt?{h:esc(alt),t:alt}:{h:'',t:''};
 }
 const pre=ctx.pre||cs.whiteSpace.startsWith('pre');
 const kids={pre,ol:tag==='OL',hidden:!shown(cs),bold:heavy(cs.fontWeight),italic:cs.fontStyle==='italic'};
 let h='',t='';
 for(const c of n.childNodes){
  const r=walk(c,kids);h+=r.h;t+=r.t;
 }
 if(hidden&&!h)return{h:'',t:''};
 const block=!/^inline/.test(cs.display)&&cs.display!=='contents';
 if(KEEP.has(tag)){
  let open=tag.toLowerCase(),attrs='';
  if(tag==='A'){
   const href=abs(n.getAttribute('href')?n.href:null);
   if(!href)return{h,t};
   attrs=' href="'+esc(href)+'"';
   const words=t.trim();
   t=words&&words!==href&&!href.startsWith('mailto:')?t+' ('+href+')':(words||href);
  }
  if((tag==='TD'||tag==='TH')){for(const k of ['colspan','rowspan'])if(n.hasAttribute(k))attrs+=' '+k+'="'+esc(n.getAttribute(k))+'"';}
  if(tag==='OL'&&n.hasAttribute('start'))attrs+=' start="'+esc(n.getAttribute('start'))+'"';
  h='<'+open+attrs+'>'+h+'</'+open+'>';
  if(/^H[1-6]$/.test(tag)||tag==='P'||tag==='PRE'||tag==='BLOCKQUOTE'||tag==='TABLE'||tag==='UL'||tag==='OL'||tag==='DL'||tag==='FIGURE')t=PARA+t+PARA;
  else if(tag==='LI'){ctx.n=(ctx.n||0)+1;t=NL+(ctx.ol?ctx.n+'. ':'• ')+t.replace(/^\s+/,'')+NL;}
  else if(tag==='TD'||tag==='TH')t=t.replace(/\n+/g,' ').trim()+'\t';
  else if(tag==='TR'||tag==='DT'||tag==='DD'||tag==='CAPTION'||tag==='FIGCAPTION'||tag==='SUMMARY'||tag==='DETAILS')t=NL+t+NL;
  else if(block)t=NL+t+NL;
  return{h,t};
 }
 if(!h)return{h:'',t:''};
 if(heavy(cs.fontWeight)&&!ctx.bold)h='<strong>'+h+'</strong>';
 if(cs.fontStyle==='italic'&&!ctx.italic)h='<em>'+h+'</em>';
 if(block){h='<div>'+h+'</div>';t=NL+t+NL;}
 else if(cs.display==='contents'){}
 else h='<span>'+h+'</span>';
 return{h,t};
}
const body=document.body||document.documentElement;
const r=walk(body,{pre:false,ol:false,hidden:false,bold:false,italic:false});
const text=r.t.replace(/[ \t]*[\n\u0003][\n\u0003 \t]*/g,m=>m.includes(PARA)?NL+NL:NL).split(NL).map(l=>l.replace(/[ \t]+$/,'').replace(/^ +/,'')).join(NL).replace(/\n{3,}/g,NL+NL).trim().replace(new RegExp(PRE_NL,'g'),NL).replace(new RegExp(PRE_SP,'g'),' ');
const title=(document.title||'').trim();
const html='<!doctype html><html><head><meta charset="utf-8"><title>'+esc(title)+'</title></head><body>'+r.h+'</body></html>';
return JSON.stringify({html,text,title});
})()"#;

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[derive(Default)]
    struct Fake {
        count: Cell<isize>,
        files: RefCell<Vec<PathBuf>>,
        doc: RefCell<Option<Document>>,
    }
    impl Clipboard for Fake {
        fn change_count(&self) -> isize {
            self.count.get()
        }
        fn put_file(&self, path: &Path) {
            self.count.set(self.count.get() + 1);
            *self.files.borrow_mut() = vec![path.to_path_buf()];
            *self.doc.borrow_mut() = None;
        }
        fn put_document(&self, doc: &Document) {
            self.count.set(self.count.get() + 1);
            self.files.borrow_mut().clear();
            *self.doc.borrow_mut() = Some(doc.clone());
        }
    }

    /// Bug note 2026-12-02T11-09-23: the button always puts the report on the clipboard: its self-contained copy when
    /// made, the file itself when the copy was lost or swept; nothing only for a file that may not be shared, or
    /// when he copied something else meanwhile.
    #[test]
    fn a_click_always_puts_the_report_on_the_clipboard() {
        let d = std::env::temp_dir().join(format!("share-copy-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let original = d.join("training-v4.html");
        let copy = d.join("Passport reader training.html");
        std::fs::write(&original, "<p>report</p>").unwrap();
        std::fs::write(&copy, "<p>report, whole</p>").unwrap();
        let cb = Fake::default();

        assert_eq!(deliver(&cb, Answer::Made(copy.clone()), &original, None), Copied::Put(copy.clone()));
        assert_eq!(*cb.files.borrow(), vec![copy.clone()]);
        // Waited for: the build lost its answer (the old code did nothing here).
        let before = cb.change_count();
        assert_eq!(deliver(&cb, Answer::Lost, &original, Some(before)), Copied::Put(original.clone()));
        assert_eq!(*cb.files.borrow(), vec![original.clone()]);
        // A copy swept away before the click: the file itself.
        assert_eq!(deliver(&cb, Answer::Made(d.join("gone.html")), &original, None), Copied::Put(original.clone()));
        // Refused: the clipboard is left alone.
        let n = cb.change_count();
        assert_eq!(deliver(&cb, Answer::Refused, &original, None), Copied::Refused);
        assert_eq!(cb.change_count(), n);
        // He copied something else while the copy was made: his stays.
        let before = cb.change_count();
        cb.put_file(Path::new("/his/own.txt"));
        assert_eq!(deliver(&cb, Answer::Made(copy.clone()), &original, Some(before)), Copied::HisOwnSince);
        assert_eq!(*cb.files.borrow(), vec![PathBuf::from("/his/own.txt")]);
        assert!(line(&original, &Copied::Put(copy.clone())).starts_with("share: copied "));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Bug note 2026-12-07T15-36-29 ("Napraw to, żeby to rzeczywiście skopiowało cały dokument do clipboarda."): the
    /// click puts the rendered document on the clipboard as HTML and plain text, with no file URL beside it; the file
    /// goes only when the rendered text could not be read; a file that may not be shared, or his own copy made
    /// meanwhile, still leaves the clipboard alone.
    #[test]
    fn bug_2026_12_07t15_36_29_a_click_copies_the_rendered_document_not_a_file() {
        let d = std::env::temp_dir().join(format!("share-copy-doc-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let original = d.join("index.html");
        std::fs::write(&original, "<main id=main></main><script src=spec.js></script>").unwrap();
        let cb = Fake::default();

        // The page's answer, as the viewer's web view hands it back.
        let reply = r#"{"html":"<!doctype html><html><body><h1>Proste prace w Koninie</h1><ul><li><a href=\"https://www.olx.pl/x\">Sprzedawca</a></li></ul></body></html>","text":"Proste prace w Koninie\n\n• Sprzedawca (https://www.olx.pl/x)","title":""}"#;
        let doc = document_from_reply(reply).expect("a document");
        assert!(doc.html.contains("<h1>Proste prace w Koninie</h1>") && doc.html.contains("href=\"https://www.olx.pl/x\""));
        assert!(doc.text.contains("• Sprzedawca (https://www.olx.pl/x)"));
        let before = cb.change_count();
        assert_eq!(deliver(&cb, Answer::Document(doc.clone()), &original, Some(before)), Copied::Document { chars: doc.text.chars().count() });
        assert_eq!(*cb.doc.borrow(), Some(doc.clone()));
        assert!(cb.files.borrow().is_empty(), "no file URL beside the words");
        assert!(line(&original, &Copied::Document { chars: 3 }).contains("rendered text"));

        // No words read (a blank page, a failed read): nothing parsed, and an empty document sends the file instead.
        assert_eq!(document_from_reply(r#"{"html":"<body></body>","text":"  \n "}"#), None);
        assert_eq!(document_from_reply("not json"), None);
        assert_eq!(document_from_reply("null"), None);
        let empty = Document { html: String::new(), text: " ".into() };
        assert_eq!(deliver(&cb, Answer::Document(empty), &original, None), Copied::Put(original.clone()));
        assert_eq!(*cb.files.borrow(), vec![original.clone()]);
        // Words without HTML get HTML made from them.
        let only = document_from_reply(r#"{"text":"a < b\n\nnext"}"#).unwrap();
        assert_eq!(only.html, "<!doctype html><html><head><meta charset=\"utf-8\"></head><body><p>a &lt; b</p><p>next</p></body></html>");

        // His own copy made while the page was read stays; a refused file sends nothing.
        let before = cb.change_count();
        cb.put_file(Path::new("/his/own.txt"));
        assert_eq!(deliver(&cb, Answer::Document(doc.clone()), &original, Some(before)), Copied::HisOwnSince);
        assert_eq!(*cb.files.borrow(), vec![PathBuf::from("/his/own.txt")]);
        let n = cb.change_count();
        assert_eq!(deliver(&cb, Answer::Refused, &original, None), Copied::Refused);
        assert_eq!(cb.change_count(), n);

        // A page that is a link to a secret file is refused before its text is read.
        #[cfg(unix)]
        {
            let secret = d.join("keys.env");
            std::fs::write(&secret, "TOKEN=x").unwrap();
            let link = d.join("innocent.html");
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(&secret, &link).unwrap();
            assert!(crate::model::share::refuses(&link));
            assert!(!crate::model::share::refuses(&original));
            assert!(!crate::model::share::refuses(&d.join("missing.html")));
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Bug note 2026-12-07T15-36-29: the page script reads the rendered DOM (computed styles, SVG labels by position),
    /// leaves scripts and styles out, and answers one JSON string with the HTML and the plain text.
    #[test]
    fn bug_2026_12_07t15_36_29_the_extraction_script_reads_the_rendered_page() {
        let js = EXTRACT_JS;
        assert!(js.starts_with("(()=>{") && js.trim_end().ends_with("})()"), "one expression, so evaluateJavaScript answers its value");
        assert!(js.contains("return JSON.stringify({html,text,title})"));
        assert!(js.contains("getComputedStyle") && js.contains("getBoundingClientRect"), "drawn, not source");
        assert!(js.contains("'SCRIPT'") && js.contains("'STYLE'"));
        assert!(js.contains("querySelectorAll('text')"), "SVG drawings give their words");
        assert!(js.contains("new URL(h,document.baseURI)"), "links made absolute");
        assert!(!js.contains("innerHTML") && !js.contains("outerHTML"), "the walk builds its own markup, never the page's source");
        // Brackets balance (outside strings and regexes this is a rough check, but a lost brace shows here).
        for (a, b) in [('(', ')'), ('{', '}'), ('[', ']')] {
            assert_eq!(js.matches(a).count(), js.matches(b).count(), "{a}{b} balance");
        }
    }

    /// Bug note 2026-12-07T15-36-29: the RTF is made from the HTML without pictures (nothing is fetched at a click);
    /// their alt text stays, other tags are untouched.
    #[test]
    fn bug_2026_12_07t15_36_29_rtf_source_has_no_pictures() {
        assert_eq!(
            without_images(r#"<p>a<img src="https://x/y.png" alt="Chart of pay">b</p><IMG src="data:x"><imgx>c</imgx>"#),
            "<p>aChart of payb</p><imgx>c</imgx>"
        );
        assert_eq!(without_images("no pictures"), "no pictures");
        assert_eq!(without_images("<img"), "");
        assert_eq!(without_images("zażółć <img alt=\"ż\"> ok"), "zażółć ż ok");
    }
}
