// Copy buttons: data-copy names the element whose text goes to the clipboard.
document.querySelectorAll("[data-copy]").forEach(function (b) {
  var label = b.textContent;
  b.addEventListener("click", function () {
    var src = document.getElementById(b.dataset.copy);
    if (!src || !navigator.clipboard) return;
    navigator.clipboard.writeText(src.textContent.trim()).then(function () {
      b.textContent = b.dataset.done;
      setTimeout(function () { b.textContent = label; }, 1600);
    });
  });
});

// The takeover diagram: the reader moves through its states, nothing autoplays.
document.querySelectorAll("[data-stepper]").forEach(function (el) {
  var states = el.dataset.states.split(" ");
  var dia = el.querySelector(".dia");
  var items = el.querySelectorAll(".says li");
  var marks = el.querySelectorAll(".evh-steps li");
  var prev = el.querySelector("[data-prev]");
  var next = el.querySelector("[data-next]");
  var count = el.querySelector("[data-count]");
  var i = 0;
  function show(n) {
    i = Math.max(0, Math.min(states.length - 1, n));
    dia.dataset.s = states[i];
    items.forEach(function (li, k) { li.hidden = k !== i; });
    marks.forEach(function (li, k) { li.className = k < i ? "is-done" : k === i ? "is-active" : ""; });
    prev.disabled = i === 0;
    next.disabled = i === states.length - 1;
    count.textContent = el.dataset.of.replace("{n}", i + 1);
  }
  prev.addEventListener("click", function () { show(i - 1); });
  next.addEventListener("click", function () { show(i + 1); });
});

// The service catalog: filter the cards as the reader types.
(function () {
  var q = document.getElementById("svc-q");
  if (!q) return;
  var none = document.getElementById("svc-none");
  q.addEventListener("input", function () {
    var v = q.value.trim().toLowerCase();
    var shown = 0;
    document.querySelectorAll("[data-group]").forEach(function (g) {
      var n = 0;
      g.querySelectorAll(".svc").forEach(function (a) {
        var hit = a.dataset.q.indexOf(v) !== -1;
        a.hidden = !hit;
        if (hit) n++;
      });
      g.hidden = n === 0;
      shown += n;
    });
    none.hidden = shown !== 0;
  });
})();
