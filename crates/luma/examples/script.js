// Loaded by script.html with <script src>.

var count = 0;

function setCount(n) {
  count = n;
  document.getElementById('count').textContent = count;
}

function reset() {
  setCount(0);
}

// Build a list from data.
['parse', 'style', 'layout', 'paint', 'script'].forEach(function (stage, i) {
  var item = document.createElement('li');
  item.textContent = 'Stage ' + (i + 1) + ': ' + stage;
  if (i % 2 === 0) item.classList.add('odd');
  document.getElementById('list').appendChild(item);
});
