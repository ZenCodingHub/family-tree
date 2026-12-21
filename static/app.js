// Small progressive-enhancement helpers. The app is fully usable without JS.
(function () {
  "use strict";

  // Auto-dismiss flash messages after a few seconds.
  document.querySelectorAll(".alert-flash").forEach(function (el) {
    setTimeout(function () {
      el.classList.add("fading");
      setTimeout(function () {
        el.remove();
      }, 700);
    }, 5000);
  });

  // Confirm before any form explicitly marked data-confirm.
  document.querySelectorAll("form[data-confirm]").forEach(function (form) {
    form.addEventListener("submit", function (e) {
      if (!window.confirm(form.dataset.confirm)) {
        e.preventDefault();
      }
    });
  });

  // Copy invite links to the clipboard (admin page).
  document.querySelectorAll(".copy-invite").forEach(function (btn) {
    btn.addEventListener("click", function () {
      var url = window.location.origin + btn.dataset.url;
      navigator.clipboard.writeText(url).then(function () {
        var old = btn.textContent;
        btn.textContent = "Copied!";
        setTimeout(function () {
          btn.textContent = old;
        }, 1500);
      });
    });
  });
})();
// Dark / light / auto theme toggle (Bootstrap 5.3 data-bs-theme).
(function () {
  "use strict";
  var mq = window.matchMedia("(prefers-color-scheme: dark)");

  function apply(theme) {
    var dark = theme === "dark" || (theme === "auto" && mq.matches);
    document.documentElement.setAttribute(
      "data-bs-theme",
      dark ? "dark" : "light",
    );
  }

  var saved = localStorage.getItem("theme") || "auto";
  apply(saved);

  var radios = document.querySelectorAll('input[name="theme"]');
  radios.forEach(function (r) {
    if (r.value === saved) r.checked = true;
    r.addEventListener("change", function () {
      localStorage.setItem("theme", r.value);
      apply(r.value);
    });
  });

  // Keep "auto" in sync with OS preference changes.
  mq.addEventListener("change", function () {
    if ((localStorage.getItem("theme") || "auto") === "auto") apply("auto");
  });
})();

// Initialize bootstrap-select searchable dropdowns, if the library is present.
(function () {
  "use strict";
  function init() {
    if (window.jQuery && jQuery.fn.selectpicker) {
      jQuery("select.selectpicker").selectpicker();
    }
  }
  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
})();

// Collect bootstrap-select multi-selects into a single comma-separated hidden
// field before submit (urlencoded forms collapse repeated fields).
(function () {
  "use strict";
  function collect(form) {
    form
      .querySelectorAll("select[multiple][data-join-to]")
      .forEach(function (sel) {
        var targetName = sel.getAttribute("data-join-to");
        var hidden = form.querySelector(
          'input[type="hidden"][data-join-name="' + targetName + '"]',
        );
        if (!hidden) {
          hidden = document.createElement("input");
          hidden.type = "hidden";
          hidden.name = targetName;
          hidden.setAttribute("data-join-name", targetName);
          form.appendChild(hidden);
        }
        var vals = Array.from(sel.selectedOptions).map(function (o) {
          return o.value;
        });
        hidden.value = vals.join(",");
      });
  }
  document.addEventListener("submit", function (e) {
    if (e.target && e.target.tagName === "FORM") collect(e.target);
  });
})();
