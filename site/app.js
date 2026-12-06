// Reads the share token from the part of the URL after '#'. That part never reaches any server,
// and this page makes no network requests: the token only goes into the buttons below.
(function () {
  "use strict";
  var ALPHABET = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

  function base58(s) {
    var bytes = [];
    for (var i = 0; i < s.length; i++) {
      var v = ALPHABET.indexOf(s[i]);
      if (v < 0) return null;
      for (var j = 0; j < bytes.length; j++) { v += bytes[j] * 58; bytes[j] = v & 255; v >>= 8; }
      while (v > 0) { bytes.push(v & 255); v >>= 8; }
    }
    for (var k = 0; k < s.length && s[k] === "1"; k++) bytes.push(0);
    return bytes.reverse();
  }

  // Same rules as the akashic CLI: compact token (v1 | gist | seed) or the older long forms.
  function valid(token) {
    if (/^ak1\.g\.[A-Za-z0-9]+\.[A-Za-z0-9_-]+$/.test(token)) return true;
    if (/^open\/g\/[A-Za-z0-9]+#[A-Za-z0-9_-]+$/.test(token)) return true;
    var b = base58(token);
    return !!b && b.length === 33 && b[0] === 1;
  }

  function installer() {
    return location.origin + location.pathname.replace(/[^/]*$/, "") + "install.sh";
  }
  document.getElementById("install").textContent = "curl -fsSL " + installer() + " | sh";

  var raw = decodeURIComponent(location.hash.slice(1)).replace(/^\/+/, "").trim();
  var show = function (id) { document.getElementById(id).hidden = false; };

  if (!raw) { show("home"); }
  else if (!valid(raw)) { show("invalid"); }
  else {
    var link = raw.indexOf("ak1.") === 0 ? raw : "akashic://" + raw;
    // The installer is served next to this page; it installs or updates akashic, then opens.
    var arg = /^[A-Za-z0-9]+$/.test(raw) ? raw : "'" + link + "'";
    document.getElementById("open").href = link;
    document.getElementById("command").textContent =
      "curl -fsSL " + installer() + " | sh -s " + arg;
    show("share");
    document.getElementById("install-section").hidden = true;
    document.title = "akashic · open shared conversation";

    // One button for everyone. It hands the link to akashic (if installed, the terminal opens), and
    // in the same click copies the install-and-open command. If no app took the link, the page
    // keeps focus, so say the command is on the clipboard and show it.
    document.getElementById("open").addEventListener("click", function () {
      var command = document.getElementById("command").textContent;
      var copied = false;
      if (navigator.clipboard) {
        navigator.clipboard.writeText(command).then(function () { copied = true; }, function () {});
      }
      var left = false;
      var onBlur = function () { left = true; };
      window.addEventListener("blur", onBlur, { once: true });
      setTimeout(function () {
        window.removeEventListener("blur", onBlur);
        if (!left && !document.hidden) {
          if (!copied) {
            document.getElementById("copied-title").textContent =
              "Copy the command below, paste it into your terminal and press Enter.";
          }
          show("copied");
          document.getElementById("manual").open = true;
        }
      }, 1200);
    });
  }

  document.querySelectorAll(".copy").forEach(function (btn) {
    btn.addEventListener("click", function () {
      var text = document.getElementById(btn.dataset.copy).textContent;
      var done = function () { btn.textContent = "Copied"; setTimeout(function () { btn.textContent = "Copy"; }, 1500); };
      if (navigator.clipboard) navigator.clipboard.writeText(text).then(done, function () {});
    });
  });
})();
