//! 浏览器扩展临时目录与 manifest 生成。

use std::fs;
use std::path::Path;

use serde::Serialize;

/// JSON 字符串字面量是 JavaScript 字符串语法的子集；非 ASCII 字符必须写成
/// `\uXXXX`，否则与生成端的字节序列分叉。
fn js_keyword_literal(url_keyword: Option<&str>) -> String {
    let text = url_keyword.unwrap_or("");
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (c as u32) > 0x7e => {
                let cp = c as u32;
                if cp <= 0xffff {
                    out.push_str(&format!("\\u{:04x}", cp));
                } else {
                    let v = cp - 0x10000;
                    out.push_str(&format!(
                        "\\u{:04x}\\u{:04x}",
                        0xd800 + (v >> 10),
                        0xdc00 + (v & 0x3ff)
                    ));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

const SNIFFER_MAIN_WORLD_TEMPLATE: &str = concat!(
    "var kw=__KW_LITERAL__;\n",
    "var origFetch=window.fetch;\n",
    "window.fetch=async function(){\n",
    "  var resp=await origFetch.apply(this,arguments);\n",
    "  var url=(typeof arguments[0]==='string')?arguments[0]:arguments[0].url;\n",
    "  if(document.visibilityState==='visible'&&url.indexOf(kw)!==-1){\n",
    "    try{var d=await resp.clone().json();\n",
    "      window.postMessage({type:'__bili_sniff__',payload:{url:url,data:d,page_url:window.location.href}},'*');\n",
    "    }catch(e){}\n",
    "  }\n",
    "  return resp;\n",
    "};\n",
    "var origOpen=XMLHttpRequest.prototype.open;\n",
    "var origSend=XMLHttpRequest.prototype.send;\n",
    "XMLHttpRequest.prototype.open=function(m,u){\n",
    "  this.__url=u;return origOpen.apply(this,arguments);};\n",
    "XMLHttpRequest.prototype.send=function(){\n",
    "  var self=this;\n",
    "  this.addEventListener('load',function(){\n",
    "    if(document.visibilityState==='visible'&&self.__url&&self.__url.indexOf(kw)!==-1){\n",
    "      try{window.postMessage({type:'__bili_sniff__',\n",
    "        payload:{url:self.__url,data:JSON.parse(self.responseText),page_url:window.location.href}},'*');\n",
    "      }catch(e){}\n",
    "    }\n",
    "  });\n",
    "  return origSend.apply(this,arguments);\n",
    "};\n",
);

fn build_sniffer_body(url_keyword: Option<&str>) -> String {
    SNIFFER_MAIN_WORLD_TEMPLATE.replace("__KW_LITERAL__", &js_keyword_literal(url_keyword))
}

pub fn build_page_reporter_js(port: u16) -> String {
    concat!(
        "(function(){\n",
        "if(window.__bili_page_reporter__)return;\n",
        "window.__bili_page_reporter__=true;\n",
        "var last='';\n",
        "function sendPage(){\n",
        "  if(document.visibilityState!=='visible')return;\n",
        "  var url=window.location.href;\n",
        "  if(url.indexOf('live.bilibili.com')===-1)return;\n",
        "  var html=document.documentElement?document.documentElement.outerHTML:'';\n",
        "  var key=url+'|'+html.length;\n",
        "  if(key===last)return;\n",
        "  last=key;\n",
        "  fetch('http://127.0.0.1:__PORT__/',{\n",
        "    method:'POST',\n",
        "    headers:{'Content-Type':'application/json'},\n",
        "    body:JSON.stringify({type:'__bili_page__',url:url,html:html})\n",
        "  }).catch(function(){});\n",
        "}\n",
        "sendPage();\n",
        "setInterval(sendPage,1000);\n",
        "document.addEventListener('visibilitychange',sendPage);\n",
        "window.addEventListener('load',sendPage);\n",
        "})();"
    )
    .replace("__PORT__", &port.to_string())
}

pub fn build_inject_js(url_keyword: Option<&str>) -> String {
    format!("(function(){{\n{}}})();", build_sniffer_body(url_keyword))
}

pub fn build_relay_js(port: u16) -> String {
    concat!(
        "window.addEventListener('message',function(e){\n",
        "  if(e.data&&e.data.type==='__bili_sniff__'){\n",
        "    fetch('http://127.0.0.1:__PORT__/',{\n",
        "      method:'POST',\n",
        "      headers:{'Content-Type':'application/json'},\n",
        "      body:JSON.stringify(e.data.payload)\n",
        "    }).catch(function(){});\n",
        "  }\n",
        "});"
    )
    .replace("__PORT__", &port.to_string())
}

pub fn build_cookie_reporter_js(
    port: u16,
    require_sessdata: bool,
    with_change_listener: bool,
    guard_line: &str,
) -> String {
    let filter_expr = if require_sessdata {
        "cookies.some(function(c){return c.name==='SESSDATA';})"
    } else {
        "cookies && cookies.length > 0"
    };
    let mut lines: Vec<String> = vec!["function reportCookies(){".to_string()];
    if !guard_line.is_empty() {
        lines.push(format!("  {}", guard_line));
    }
    lines.extend(
        [
            "  chrome.cookies.getAll({domain:'.bilibili.com'},function(cookies){".to_string(),
            format!("    if(!({}))return;", filter_expr),
            "    fetch('http://127.0.0.1:__PORT__/',{".to_string(),
            "      method:'POST',".to_string(),
            "      headers:{'Content-Type':'application/json'},".to_string(),
            "      body:JSON.stringify({type:'__bili_cookies__',cookies:cookies})".to_string(),
            "    }).catch(function(){});".to_string(),
            "  });".to_string(),
            "}".to_string(),
            "reportCookies();".to_string(),
            "setInterval(reportCookies,3000);".to_string(),
        ]
        .map(|line| line.replace("__PORT__", &port.to_string())),
    );
    if with_change_listener {
        lines.extend([
            "chrome.cookies.onChanged.addListener(function(changeInfo){".to_string(),
            "  if(changeInfo.cookie.domain.includes('bilibili.com')){".to_string(),
            "    reportCookies();".to_string(),
            "  }".to_string(),
            "});".to_string(),
        ]);
    }
    lines.join("\n")
}

pub fn build_chrome_background_js(
    port: u16,
    url_keyword: Option<&str>,
    need_net: bool,
    need_cookie: bool,
) -> String {
    let mut parts: Vec<String> = vec![
        format!(
            "var NEED_NET = {};\n",
            if need_net { "true" } else { "false" }
        ),
        format!(
            "var NEED_COOKIE = {};\n",
            if need_cookie { "true" } else { "false" }
        ),
        "var injectedTabs = {};\n".to_string(),
        format!("var PORT = {};\n", port),
        concat!(
            "function injectTab(tabId) {\n",
            "  if (!NEED_NET || injectedTabs[tabId]) return;\n",
            "  injectedTabs[tabId] = true;\n",
            "  chrome.scripting.executeScript({\n",
            "    target: {tabId: tabId},\n",
            "    world: 'ISOLATED',\n",
            "    func: function() {\n"
        )
        .to_string(),
        build_relay_js(port),
        concat!(
            "\n    }\n",
            "  });\n",
            "  chrome.scripting.executeScript({\n",
            "    target: {tabId: tabId},\n",
            "    world: 'MAIN',\n",
            "    func: function() {\n",
            "      if (window.__bili_sniff_injected__) return;\n",
            "      window.__bili_sniff_injected__ = true;\n"
        )
        .to_string(),
        build_sniffer_body(url_keyword),
        "\n    }\n  });\n}\n".to_string(),
    ];
    if need_net {
        parts.push(concat!(
            "chrome.tabs.onUpdated.addListener(function(tabId, changeInfo, tab) {\n",
            "  if (changeInfo.status === 'loading') {\n",
            "    delete injectedTabs[tabId];\n",
            "    return;\n",
            "  }\n",
            "  if (changeInfo.status === 'complete' && tab.url && tab.url.indexOf('bilibili.com') !== -1) {\n",
            "    injectTab(tabId);\n",
            "  }\n",
            "});\n",
            "chrome.tabs.query({url: '*://*.bilibili.com/*'}, function(tabs) {\n",
            "  tabs.forEach(function(tab) { injectTab(tab.id); });\n",
            "});\n"
        )
        .to_string());
    }
    parts.push(build_cookie_reporter_js(
        port,
        false,
        true,
        "if (!NEED_COOKIE) return;",
    ));
    parts.concat()
}

fn json_str(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

fn compact_arr(items: &[String]) -> String {
    format!("[{}]", items.join(", "))
}

fn compact_obj(fields: &[(&str, String)]) -> String {
    let body = fields
        .iter()
        .map(|(key, value)| format!("\"{}\": {}", key, value))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{{{}}}", body)
}

#[derive(Serialize)]
struct Background {
    service_worker: &'static str,
}

#[derive(Serialize)]
struct ContentScript {
    matches: Vec<&'static str>,
    js: Vec<&'static str>,
    run_at: &'static str,
}

#[derive(Serialize)]
struct ChromeManifest {
    manifest_version: u32,
    name: &'static str,
    version: &'static str,
    permissions: Vec<&'static str>,
    host_permissions: Vec<&'static str>,
    background: Background,
    content_scripts: Vec<ContentScript>,
}

// 扩展脚本由浏览器按字节加载，行尾用 CRLF 落盘才能与生成端逐字一致。
fn write_utf8_crlf(path: &Path, content: &str) -> std::io::Result<()> {
    fs::write(path, content.replace('\n', "\r\n"))
}

pub fn write_edge_extension(
    ext_dir: &Path,
    port: u16,
    url_keyword: Option<&str>,
    need_net: bool,
    need_cookie: bool,
    need_page: bool,
) -> std::io::Result<()> {
    let mut fields: Vec<(&str, String)> = vec![
        ("manifest_version", "3".to_string()),
        ("name", json_str("BiliSniff")),
        ("version", json_str("1.0")),
    ];
    let mut hosts = vec![json_str("http://127.0.0.1/*")];
    if need_cookie {
        hosts.push(json_str("*://*.bilibili.com/*"));
    }
    fields.push(("host_permissions", compact_arr(&hosts)));

    let mut scripts: Vec<String> = Vec::new();
    if need_net {
        scripts.push(compact_obj(&[
            ("matches", compact_arr(&[json_str("*://*.bilibili.com/*")])),
            ("js", compact_arr(&[json_str("inject.js")])),
            ("run_at", json_str("document_start")),
            ("world", json_str("MAIN")),
        ]));
        scripts.push(compact_obj(&[
            ("matches", compact_arr(&[json_str("*://*.bilibili.com/*")])),
            ("js", compact_arr(&[json_str("relay.js")])),
            ("run_at", json_str("document_start")),
        ]));
    }
    if need_page {
        scripts.push(compact_obj(&[
            ("matches", compact_arr(&[json_str("*://*.bilibili.com/*")])),
            ("js", compact_arr(&[json_str("page.js")])),
            ("run_at", json_str("document_idle")),
        ]));
    }
    fields.push(("content_scripts", compact_arr(&scripts)));
    if need_cookie {
        fields.push(("permissions", compact_arr(&[json_str("cookies")])));
        fields.push((
            "background",
            compact_obj(&[("service_worker", json_str("background.js"))]),
        ));
    }
    write_utf8_crlf(&ext_dir.join("manifest.json"), &compact_obj(&fields))?;

    if need_net {
        write_utf8_crlf(&ext_dir.join("inject.js"), &build_inject_js(url_keyword))?;
        write_utf8_crlf(&ext_dir.join("relay.js"), &build_relay_js(port))?;
    }
    if need_page {
        write_utf8_crlf(&ext_dir.join("page.js"), &build_page_reporter_js(port))?;
    }
    if need_cookie {
        write_utf8_crlf(
            &ext_dir.join("background.js"),
            &build_cookie_reporter_js(port, true, false, ""),
        )?;
    }
    Ok(())
}

pub fn write_chrome_extension(
    ext_dir: &Path,
    port: u16,
    url_keyword: Option<&str>,
    need_net: bool,
    need_cookie: bool,
    need_page: bool,
) -> std::io::Result<()> {
    let background_js = build_chrome_background_js(port, url_keyword, need_net, need_cookie);
    let mut content_scripts = Vec::new();
    if need_net {
        content_scripts.push(ContentScript {
            matches: vec!["*://*.bilibili.com/*"],
            js: vec!["relay.js"],
            run_at: "document_start",
        });
    }
    if need_page {
        content_scripts.push(ContentScript {
            matches: vec!["*://*.bilibili.com/*"],
            js: vec!["page.js"],
            run_at: "document_idle",
        });
    }
    let manifest = ChromeManifest {
        manifest_version: 3,
        name: "BiliSniff",
        version: "1.0",
        permissions: vec!["scripting", "tabs", "cookies"],
        host_permissions: vec!["http://127.0.0.1/*", "*://*.bilibili.com/*"],
        background: Background {
            service_worker: "background.js",
        },
        content_scripts,
    };
    let manifest_json =
        serde_json::to_string_pretty(&manifest).unwrap_or_else(|_| "{}".to_string());
    write_utf8_crlf(&ext_dir.join("manifest.json"), &manifest_json)?;
    write_utf8_crlf(&ext_dir.join("background.js"), &background_js)?;
    if need_net {
        write_utf8_crlf(&ext_dir.join("relay.js"), &build_relay_js(port))?;
    }
    if need_page {
        write_utf8_crlf(&ext_dir.join("page.js"), &build_page_reporter_js(port))?;
    }
    Ok(())
}
