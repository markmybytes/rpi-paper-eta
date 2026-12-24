/* Paper ETA — JS islands (T4.3). Everything here only *enhances* a form
 * that already works without JS:
 *   1. cron picker: live cron line + next-run preview while picking;
 *   2. delete confirmation.
 * No fetch() in any form path; the server recomputes and re-validates the
 * cron string at save time regardless of what the client shows. */

(function () {
  "use strict";

  /* --- cron picker --------------------------------------------------- */
  var form = document.getElementById("schedule-form");
  if (!form) return;

  var pad = function (n) { return String(n).padStart(2, "0"); };
  var num = function (name) {
    var el = form.querySelector('[name="' + name + '"]');
    var v = el ? parseInt(el.value, 10) : NaN;
    return isFinite(v) ? v : null;
  };

  /* Mirror of the server-side compose (web::cron); display only. */
  function composeCron() {
    var mode = form.querySelector('[name="mode"]').value;
    if (mode === "minutes") {
      var n = num("every_n");
      return n && n >= 1 && n <= 59 ? "*/" + n + " * * * *" : null;
    }
    if (mode === "hourly") {
      var m = num("at_minute");
      return m !== null && m <= 59 ? m + " * * * *" : null;
    }
    if (mode === "daily" || mode === "weekdays") {
      var h = num("hour"), min = num("minute");
      if (h === null || min === null || h > 23 || min > 59) return null;
      var base = min + " " + h + " * * ";
      if (mode === "daily") return base + "*";
      var days = Array.prototype.slice
        .call(form.querySelectorAll('[name="weekday"]:checked'))
        .map(function (el) { return el.value; })
        .sort();
      return days.length ? base + days.join(",") : null;
    }
    var custom = form.querySelector('[name="custom"]');
    return custom && custom.value.trim() ? custom.value.trim() : null;
  }

  var line = document.getElementById("cron-line");
  var next = document.getElementById("cron-next");
  var previewUrl = form.getAttribute("data-preview-url");
  var previewTimer = null;

  function showNext(cron) {
    if (!next || !previewUrl) return;
    if (!cron) { next.textContent = ""; return; }
    fetch(previewUrl + "?cron=" + encodeURIComponent(cron), {
      headers: { Accept: "application/json" }
    })
      .then(function (r) { return r.ok ? r.json() : null; })
      .then(function (data) {
        if (!next || !data) return;
        var text = data.next_run
          ? next.getAttribute("data-label") + ": " + data.next_run
          : "";
        next.textContent = text;
      })
      .catch(function () { /* preview is an enhancement only */ });
  }

  function update() {
    var cron = composeCron();
    if (line) line.textContent = cron || "—";
    if (next) {
      window.clearTimeout(previewTimer);
      previewTimer = window.setTimeout(function () { showNext(cron); }, 300);
    }
  }

  form.addEventListener("input", update);
  form.addEventListener("change", update);
  form.addEventListener("submit", function () {
    /* the picker composes on the server; no client field to fake */
  });
  update();

  /* Server-computed "Next refresh" label for the preview line. */
  if (next && !next.getAttribute("data-label")) {
    var staticText = next.textContent.split(":")[0];
    next.setAttribute("data-label", staticText || "Next refresh");
  }

  /* --- delete confirmation ------------------------------------------- */
  document.querySelectorAll("form[data-confirm]").forEach(function (el) {
    el.addEventListener("submit", function (event) {
      var verb = el.querySelector("button");
      var ok = window.confirm((verb ? verb.textContent : "Delete") + "?");
      if (!ok) event.preventDefault();
    });
  });
})();
