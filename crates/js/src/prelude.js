// The DOM, as scripts see it. Evaluated once in every page's global scope,
// before any of the page's scripts.
//
// Everything here is ordinary JavaScript over one host function,
// `__luma_host(op, ...args)` (see `host.rs`): a node is a number on the
// host side and a wrapper object here. That keeps the engine's side tiny,
// so any engine that can run this file can run pages.
//
// Plain ES5 on purpose (see `engine/luma.rs`): no classes, no `let`, no
// arrow functions, no `Map`. `Promise` and `Proxy` are used only if they
// exist.
(function (global, host) {
  'use strict';

  try { delete global.__luma_host; } catch (e) { /* stays, harmlessly */ }
  // Pages can replace `eval`, and would be handed other sites' scripts.
  var evaluate = global.eval;

  function def(target, name, get, set) {
    Object.defineProperty(target, name, {
      get: get, set: set, enumerable: true, configurable: true
    });
  }
  function hidden(target, name, value) {
    Object.defineProperty(target, name, {
      value: value, writable: true, enumerable: false, configurable: true
    });
  }
  function inherit(child, parent) {
    child.prototype = Object.create(parent.prototype);
    hidden(child.prototype, 'constructor', child);
  }

  // ----- console -----------------------------------------------------------

  function format(value, nested) {
    try {
      if (typeof value === 'string') return nested ? JSON.stringify(value) : value;
      if (value instanceof Error) return value.stack || String(value);
      if (value instanceof Node) return describe(value);
      if (typeof value === 'function') return 'function ' + (value.name || '') + '()';
      if (value && typeof value === 'object') {
        var json = JSON.stringify(value);
        if (json !== undefined) return json;
      }
      return String(value);
    } catch (e) {
      return '[object]';
    }
  }
  function describe(node) {
    if (node.nodeType !== 1) return node.nodeName;
    var names = host('attr_names', node.__id), out = '<' + node.localName;
    for (var i = 0; i < names.length; i++) {
      out += ' ' + names[i] + '="' + host('attr', node.__id, names[i]) + '"';
    }
    return out + '>';
  }
  function log(level, args) {
    var parts = [];
    for (var i = 0; i < args.length; i++) parts.push(format(args[i], false));
    host('log', level, parts.join(' '));
  }
  function logger(level) {
    return function () { log(level, arguments); };
  }
  function reportError(error) {
    host('log', 'error', 'Uncaught ' + format(error, false));
  }

  global.console = {
    log: logger('log'), info: logger('log'), debug: logger('log'),
    warn: logger('warn'), error: logger('error'), trace: logger('log'),
    assert: function (ok) {
      if (!ok) {
        log('error', ['Assertion failed:'].concat(Array.prototype.slice.call(arguments, 1)));
      }
    },
    group: function () {}, groupCollapsed: function () {}, groupEnd: function () {},
    time: function () {}, timeEnd: function () {}, table: logger('log'), dir: logger('log')
  };

  // ----- events ------------------------------------------------------------

  var clock = 0; // Milliseconds since the page started.

  // A replayed page sees the time it was recorded at.
  var recorded = host('recorded');
  if (recorded) {
    var RealDate = Date, behind = RealDate.now() - RealDate.parse(recorded);
    var now = function () { return RealDate.now() - behind; };
    global.Date = RealDate.prototype.constructor = new Proxy(RealDate, {
      construct: function (target, args, as) {
        return Reflect.construct(target, args.length ? args : [now()], as);
      },
      apply: function () { return new RealDate(now()).toString(); },
      get: function (target, name) { return name === 'now' ? now : target[name]; }
    });
  }

  function Event(type, init) {
    this.type = String(type);
    this.bubbles = !!(init && init.bubbles);
    this.cancelable = !!(init && init.cancelable);
    this.defaultPrevented = false;
    this.target = null;
    this.currentTarget = null;
    this.eventPhase = 0;
    this.timeStamp = clock;
    this.isTrusted = false;
    hidden(this, '__stopped', false);
    hidden(this, '__stoppedNow', false);
  }
  Event.prototype.preventDefault = function () {
    if (this.cancelable) this.defaultPrevented = true;
  };
  Event.prototype.stopPropagation = function () { this.__stopped = true; };
  Event.prototype.stopImmediatePropagation = function () {
    this.__stopped = true;
    this.__stoppedNow = true;
  };

  function CustomEvent(type, init) {
    Event.call(this, type, init);
    this.detail = init && init.detail !== undefined ? init.detail : null;
  }
  inherit(CustomEvent, Event);

  function MouseEvent(type, init) {
    Event.call(this, type, init);
    this.clientX = this.pageX = this.x = (init && +init.clientX) || 0;
    this.clientY = this.pageY = this.y = (init && +init.clientY) || 0;
    this.button = 0;
  }
  inherit(MouseEvent, Event);

  function EventTarget() {}
  function targetOf(self) {
    return self === undefined || self === null ? global : self;
  }
  EventTarget.prototype.addEventListener = function (type, listener, options) {
    var self = targetOf(this);
    if (typeof listener !== 'function' &&
        !(listener && typeof listener.handleEvent === 'function')) return;
    if (!self.__listeners) hidden(self, '__listeners', {});
    type = String(type);
    var capture = options === true || !!(options && options.capture);
    var list = self.__listeners[type] || (self.__listeners[type] = []);
    for (var i = 0; i < list.length; i++) {
      if (list[i].listener === listener && list[i].capture === capture) return;
    }
    list.push({
      listener: listener, capture: capture, once: !!(options && options.once)
    });
  };
  EventTarget.prototype.removeEventListener = function (type, listener, options) {
    var self = targetOf(this);
    var list = self.__listeners && self.__listeners[String(type)];
    if (!list) return;
    var capture = options === true || !!(options && options.capture);
    for (var i = 0; i < list.length; i++) {
      if (list[i].listener === listener && list[i].capture === capture) {
        list.splice(i, 1);
        return;
      }
    }
  };
  EventTarget.prototype.dispatchEvent = function (event) {
    if (!(event instanceof Event)) throw new TypeError('dispatchEvent needs an Event');
    return dispatch(targetOf(this), event);
  };

  // Handlers written as attributes (`onclick="..."`), compiled once each.
  var compiled = {};
  function attributeHandler(target, type) {
    if (!(target instanceof Element)) return null;
    var source = host('attr', target.__id, 'on' + type);
    if (source === null) return null;
    if (!Object.prototype.hasOwnProperty.call(compiled, source)) {
      try {
        compiled[source] = new Function('event', source);
      } catch (e) {
        reportError(e);
        compiled[source] = null;
      }
    }
    return compiled[source];
  }

  function invoke(target, event, phase) {
    event.currentTarget = target;
    event.eventPhase = phase;
    if (phase !== 1) {
      var handler = target['on' + event.type];
      if (handler === undefined) handler = attributeHandler(target, event.type);
      if (typeof handler === 'function') {
        try {
          if (handler.call(target, event) === false) event.preventDefault();
        } catch (e) {
          reportError(e);
        }
      }
    }
    var list = target.__listeners && target.__listeners[event.type];
    if (!list) return;
    list = list.slice();
    for (var i = 0; i < list.length && !event.__stoppedNow; i++) {
      var entry = list[i];
      if ((phase === 1 && !entry.capture) || (phase === 3 && entry.capture)) continue;
      if (entry.once) target.removeEventListener(event.type, entry.listener, entry.capture);
      try {
        if (typeof entry.listener === 'function') entry.listener.call(target, event);
        else entry.listener.handleEvent(event);
      } catch (e) {
        reportError(e);
      }
    }
  }

  function dispatch(target, event) {
    // The path: the target, its ancestors, then the window.
    var path = [target];
    if (target instanceof Node) {
      for (var id = parentInPath(target.__id); id !== null; id = parentInPath(id)) {
        path.push(wrap(id));
      }
      if (path[path.length - 1] === document) path.push(global);
    }
    event.target = target;
    var i, outer = global.event;
    global.event = event;
    for (i = path.length - 1; i > 0 && !event.__stopped; i--) invoke(path[i], event, 1);
    if (!event.__stopped) invoke(target, event, 2);
    if (event.bubbles) {
      for (i = 1; i < path.length && !event.__stopped; i++) invoke(path[i], event, 3);
    }
    global.event = outer;
    event.currentTarget = null;
    event.eventPhase = 0;
    return !event.defaultPrevented;
  }

  // ----- nodes -------------------------------------------------------------

  var wrappers = {};
  // The prototype of elements named `name`; refined once the element
  // classes exist.
  var prototypeFor = function () { return HTMLElement.prototype; };
  // More that later sections fill in: the prototypes of shadow roots and
  // doctypes, what a list of nodes is, and where events go from the top
  // of a tree.
  var shadowPrototype = null, doctypePrototype = null;
  var listOf = function (nodes) { return nodes; };
  var parentInPath = function (id) { return host('parent', id); };

  // The one wrapper of the host's node `id`.
  function wrap(id) {
    if (id === null || id === undefined) return null;
    var node = wrappers[id];
    if (node) return node;
    var kind = host('kind', id);
    var proto = kind === 1 ? prototypeFor(host('name', id))
      : kind === 3 ? Text.prototype
      : kind === 8 ? Comment.prototype
      : kind === 9 ? Document.prototype
      : kind === 11
        ? (shadowPrototype && host('name', id) === '#shadow-root'
          ? shadowPrototype : DocumentFragment.prototype)
      : kind === 10 && doctypePrototype ? doctypePrototype
      : Node.prototype;
    node = Object.create(proto);
    Object.defineProperty(node, '__id', { value: id });
    wrappers[id] = node;
    return node;
  }
  function wrapAll(ids) {
    var out = [];
    for (var i = 0; i < ids.length; i++) out.push(wrap(ids[i]));
    return listOf(out);
  }
  function elementsOf(ids) {
    var out = [];
    for (var i = 0; i < ids.length; i++) {
      if (host('kind', ids[i]) === 1) out.push(wrap(ids[i]));
    }
    return listOf(out);
  }
  // The nearest element sibling in one direction.
  function elementFrom(id, step) {
    while (id !== null && host('kind', id) !== 1) id = host(step, id);
    return wrap(id);
  }

  function Node() { throw new TypeError('Illegal constructor'); }
  inherit(Node, EventTarget);
  Node.ELEMENT_NODE = Node.prototype.ELEMENT_NODE = 1;
  Node.TEXT_NODE = Node.prototype.TEXT_NODE = 3;
  Node.COMMENT_NODE = Node.prototype.COMMENT_NODE = 8;
  Node.DOCUMENT_NODE = Node.prototype.DOCUMENT_NODE = 9;
  Node.DOCUMENT_TYPE_NODE = Node.prototype.DOCUMENT_TYPE_NODE = 10;
  Node.DOCUMENT_FRAGMENT_NODE = Node.prototype.DOCUMENT_FRAGMENT_NODE = 11;

  function asNode(value) {
    if (value instanceof Node) return value;
    throw new TypeError('The value is not a Node');
  }
  // A node, or a string as a text node (`append('text')`).
  function toNode(value) {
    return value instanceof Node ? value : wrap(host('create_text', String(value)));
  }
  // Insert `child` (or a fragment's children) into `parent` before `before`.
  function insert(parent, child, before) {
    asNode(child);
    var reference = before ? asNode(before).__id : null;
    if (child.nodeType === 11) {
      var ids = host('children', child.__id);
      for (var i = 0; i < ids.length; i++) host('insert', parent.__id, ids[i], reference);
    } else {
      host('insert', parent.__id, child.__id, reference);
    }
    return child;
  }

  var N = Node.prototype;
  def(N, 'nodeType', function () { return host('kind', this.__id); });
  def(N, 'nodeName', function () {
    var name = host('name', this.__id);
    return this.nodeType === 1 ? name.toUpperCase() : name;
  });
  def(N, 'parentNode', function () {
    var parent = wrap(host('parent', this.__id));
    return parent;
  });
  def(N, 'parentElement', function () {
    var parent = wrap(host('parent', this.__id));
    return parent && parent.nodeType === 1 ? parent : null;
  });
  def(N, 'childNodes', function () { return wrapAll(host('children', this.__id)); });
  def(N, 'firstChild', function () { return wrap(host('first', this.__id)); });
  def(N, 'lastChild', function () { return wrap(host('last', this.__id)); });
  def(N, 'nextSibling', function () { return wrap(host('next', this.__id)); });
  def(N, 'previousSibling', function () { return wrap(host('prev', this.__id)); });
  def(N, 'ownerDocument', function () { return this === document ? null : document; });
  def(N, 'isConnected', function () {
    var id = this.__id;
    for (var parent = host('parent', id); parent !== null; parent = host('parent', id)) {
      id = parent;
    }
    return host('kind', id) === 9;
  });
  def(N, 'textContent',
    function () { return host('text', this.__id); },
    function (value) {
      host('set_text', this.__id, value === null || value === undefined ? '' : String(value));
    });
  def(N, 'nodeValue',
    function () {
      var kind = this.nodeType;
      return kind === 3 || kind === 8 ? host('text', this.__id) : null;
    },
    function (value) {
      var kind = this.nodeType;
      if (kind === 3 || kind === 8) host('set_text', this.__id, String(value));
    });
  N.hasChildNodes = function () { return host('first', this.__id) !== null; };
  N.appendChild = function (child) { return insert(this, child, null); };
  N.insertBefore = function (child, before) { return insert(this, child, before); };
  N.removeChild = function (child) {
    if (asNode(child).parentNode !== this) {
      throw new Error('NotFoundError: the node is not a child of this node');
    }
    host('remove', child.__id);
    return child;
  };
  N.replaceChild = function (child, old) {
    if (asNode(old).parentNode !== this) {
      throw new Error('NotFoundError: the node is not a child of this node');
    }
    insert(this, child, old);
    host('remove', old.__id);
    return old;
  };
  N.cloneNode = function (deep) { return wrap(host('clone', this.__id, !!deep)); };
  N.contains = function (other) {
    if (!(other instanceof Node)) return false;
    for (var id = other.__id; id !== null; id = host('parent', id)) {
      if (id === this.__id) return true;
    }
    return false;
  };
  N.getRootNode = function () {
    var id = this.__id;
    for (var parent = host('parent', id); parent !== null; parent = host('parent', id)) {
      id = parent;
    }
    return wrap(id);
  };
  N.isSameNode = function (other) { return other === this; };

  // Methods shared by everything that can sit in a child list.
  function childMethods(P) {
    P.remove = function () { host('remove', this.__id); };
    P.before = function () {
      var parent = this.parentNode;
      if (!parent) return;
      for (var i = 0; i < arguments.length; i++) insert(parent, toNode(arguments[i]), this);
    };
    P.after = function () {
      var parent = this.parentNode;
      if (!parent) return;
      var next = this.nextSibling;
      for (var i = 0; i < arguments.length; i++) insert(parent, toNode(arguments[i]), next);
    };
    P.replaceWith = function () {
      var parent = this.parentNode;
      if (!parent) return;
      for (var i = 0; i < arguments.length; i++) insert(parent, toNode(arguments[i]), this);
      host('remove', this.__id);
    };
  }
  // Methods shared by everything that has children.
  function parentMethods(P) {
    def(P, 'children', function () { return elementsOf(host('children', this.__id)); });
    def(P, 'childElementCount', function () { return this.children.length; });
    def(P, 'firstElementChild', function () {
      return elementFrom(host('first', this.__id), 'next');
    });
    def(P, 'lastElementChild', function () {
      return elementFrom(host('last', this.__id), 'prev');
    });
    P.append = function () {
      for (var i = 0; i < arguments.length; i++) insert(this, toNode(arguments[i]), null);
    };
    P.prepend = function () {
      var first = this.firstChild;
      for (var i = 0; i < arguments.length; i++) insert(this, toNode(arguments[i]), first);
    };
    P.replaceChildren = function () {
      host('set_text', this.__id, '');
      this.append.apply(this, arguments);
    };
    P.querySelector = function (selector) {
      return wrap(host('query', this.__id, String(selector), false));
    };
    P.querySelectorAll = function (selector) {
      return wrapAll(host('query', this.__id, String(selector), true));
    };
    P.getElementsByTagName = function (name) {
      return this.querySelectorAll(String(name));
    };
    P.getElementsByClassName = function (names) {
      var classes = String(names).split(/\s+/).filter(function (c) { return c; });
      if (!classes.length) return [];
      try {
        return this.querySelectorAll('.' + classes.join('.'));
      } catch (e) {
        return [];
      }
    };
  }

  // ----- text and comments -------------------------------------------------

  function CharacterData() { throw new TypeError('Illegal constructor'); }
  inherit(CharacterData, Node);
  def(CharacterData.prototype, 'data',
    function () { return host('text', this.__id); },
    function (value) { host('set_text', this.__id, String(value)); });
  def(CharacterData.prototype, 'length', function () { return this.data.length; });
  childMethods(CharacterData.prototype);

  function Text() { throw new TypeError('Illegal constructor'); }
  inherit(Text, CharacterData);
  def(Text.prototype, 'wholeText', function () { return this.data; });
  function Comment() { throw new TypeError('Illegal constructor'); }
  inherit(Comment, CharacterData);

  // ----- elements ----------------------------------------------------------

  function Element() { throw new TypeError('Illegal constructor'); }
  inherit(Element, Node);
  var E = Element.prototype;
  childMethods(E);
  parentMethods(E);

  def(E, 'localName', function () { return host('name', this.__id); });
  def(E, 'tagName', function () { return host('name', this.__id).toUpperCase(); });
  [E, CharacterData.prototype].forEach(function (P) {
    def(P, 'nextElementSibling', function () {
      return elementFrom(host('next', this.__id), 'next');
    });
    def(P, 'previousElementSibling', function () {
      return elementFrom(host('prev', this.__id), 'prev');
    });
  });
  def(E, 'innerHTML',
    function () { return host('html', this.__id, false); },
    function (value) {
      host('set_html', this.__id, value === null || value === undefined ? '' : String(value));
    });
  def(E, 'outerHTML', function () { return host('html', this.__id, true); });
  def(E, 'attributes', function () {
    var names = host('attr_names', this.__id), out = [];
    for (var i = 0; i < names.length; i++) {
      var item = { name: names[i], value: host('attr', this.__id, names[i]), specified: true };
      out.push(item);
      if (!(names[i] in out)) hidden(out, names[i], item);
    }
    hidden(out, 'item', function (index) { return this[index] || null; });
    hidden(out, 'getNamedItem', function (name) {
      return this.filter(function (a) { return a.name === String(name).toLowerCase(); })[0] || null;
    });
    return out;
  });
  E.getAttribute = function (name) { return host('attr', this.__id, String(name)); };
  E.setAttribute = function (name, value) {
    host('set_attr', this.__id, String(name), String(value));
  };
  E.removeAttribute = function (name) { host('remove_attr', this.__id, String(name)); };
  E.hasAttribute = function (name) { return host('attr', this.__id, String(name)) !== null; };
  E.hasAttributes = function () { return host('attr_names', this.__id).length > 0; };
  E.getAttributeNames = function () { return host('attr_names', this.__id); };
  E.toggleAttribute = function (name, force) {
    var on = force === undefined ? !this.hasAttribute(name) : !!force;
    if (on) {
      if (!this.hasAttribute(name)) this.setAttribute(name, '');
    } else {
      this.removeAttribute(name);
    }
    return on;
  };
  E.matches = function (selector) { return host('matches', this.__id, String(selector)); };
  E.closest = function (selector) {
    selector = String(selector);
    for (var id = this.__id; id !== null; id = host('parent', id)) {
      if (host('kind', id) === 1 && host('matches', id, selector)) return wrap(id);
    }
    return null;
  };
  function insertAdjacent(element, position, nodes) {
    var parent = element.parentNode, where = String(position).toLowerCase(), i;
    if (where === 'afterbegin') {
      var first = element.firstChild;
      for (i = 0; i < nodes.length; i++) insert(element, nodes[i], first);
    } else if (where === 'beforeend') {
      for (i = 0; i < nodes.length; i++) insert(element, nodes[i], null);
    } else if (where === 'beforebegin' || where === 'afterend') {
      if (!parent) return;
      var before = where === 'beforebegin' ? element : element.nextSibling;
      for (i = 0; i < nodes.length; i++) insert(parent, nodes[i], before);
    } else {
      throw new SyntaxError("'" + position + "' is not a valid position");
    }
  }
  E.insertAdjacentHTML = function (position, html) {
    // Parsed as the content of an element like the one it lands in.
    var inside = /^(afterbegin|beforeend)$/i.test(String(position));
    var context = inside ? this : this.parentNode;
    var name = context && context.nodeType === 1 ? context.localName : 'div';
    var holder = host('create_element', name);
    host('set_html', holder, String(html));
    insertAdjacent(this, position, wrapAll(host('children', holder)));
  };
  E.insertAdjacentElement = function (position, element) {
    insertAdjacent(this, position, [asNode(element)]);
    return element;
  };
  E.insertAdjacentText = function (position, text) {
    insertAdjacent(this, position, [toNode(String(text))]);
  };

  // Attributes that are also properties.
  function reflect(P, property, attribute) {
    def(P, property,
      function () {
        var value = host('attr', this.__id, attribute);
        return value === null ? '' : value;
      },
      function (value) { host('set_attr', this.__id, attribute, String(value)); });
  }
  function reflectUrl(P, property) {
    def(P, property,
      function () {
        var value = host('attr', this.__id, property);
        return value === null ? '' : host('resolve', value);
      },
      function (value) { host('set_attr', this.__id, property, String(value)); });
  }
  function reflectBoolean(P, property, attribute) {
    def(P, property,
      function () { return host('attr', this.__id, attribute) !== null; },
      function (value) {
        if (value) host('set_attr', this.__id, attribute, '');
        else host('remove_attr', this.__id, attribute);
      });
  }
  reflect(E, 'id', 'id');
  reflect(E, 'className', 'class');

  function DOMTokenList(element) { hidden(this, '__element', element); }
  function tokens(list) {
    var value = host('attr', list.__element.__id, 'class');
    return value === null ? [] : value.split(/\s+/).filter(function (t) { return t; });
  }
  function setTokens(list, values) {
    host('set_attr', list.__element.__id, 'class', values.join(' '));
  }
  var L = DOMTokenList.prototype;
  def(L, 'length', function () { return tokens(this).length; });
  def(L, 'value',
    function () { return tokens(this).join(' '); },
    function (value) { host('set_attr', this.__element.__id, 'class', String(value)); });
  L.item = function (index) {
    var all = tokens(this);
    return index >= 0 && index < all.length ? all[index] : null;
  };
  L.contains = function (token) { return tokens(this).indexOf(String(token)) >= 0; };
  L.add = function () {
    var all = tokens(this);
    for (var i = 0; i < arguments.length; i++) {
      var token = String(arguments[i]);
      if (token && all.indexOf(token) < 0) all.push(token);
    }
    setTokens(this, all);
  };
  L.remove = function () {
    var gone = Array.prototype.map.call(arguments, String);
    setTokens(this, tokens(this).filter(function (t) { return gone.indexOf(t) < 0; }));
  };
  L.toggle = function (token, force) {
    token = String(token);
    var on = force === undefined ? !this.contains(token) : !!force;
    if (on) this.add(token);
    else this.remove(token);
    return on;
  };
  L.replace = function (old, token) {
    var all = tokens(this), at = all.indexOf(String(old));
    if (at < 0) return false;
    all[at] = String(token);
    setTokens(this, all);
    return true;
  };
  L.forEach = function (callback, self) { tokens(this).forEach(callback, self); };
  L.toString = function () { return this.value; };
  def(E, 'classList', function () {
    if (!this.__classList) hidden(this, '__classList', new DOMTokenList(this));
    return this.__classList;
  });

  // ----- inline styles -----------------------------------------------------

  // `element.style`: a view of the `style` attribute.
  function CSSStyleDeclaration(element) { hidden(this, '__element', element); }
  var S = CSSStyleDeclaration.prototype;
  def(S, 'cssText',
    function () {
      var value = host('attr', this.__element.__id, 'style');
      return value === null ? '' : value;
    },
    function (value) { host('set_attr', this.__element.__id, 'style', String(value)); });
  S.getPropertyValue = function (name) {
    return host('style', this.__element.__id, String(name));
  };
  S.setProperty = function (name, value, priority) {
    value = value === null || value === undefined ? '' : String(value);
    if (value && priority) value += ' !' + priority;
    host('set_style', this.__element.__id, String(name), value);
  };
  S.removeProperty = function (name) {
    var old = this.getPropertyValue(name);
    host('set_style', this.__element.__id, String(name), '');
    return old;
  };
  // One accessor per property, as `backgroundColor` and `background-color`.
  ('align-content align-items align-self animation animation-delay ' +
    'animation-direction animation-duration animation-fill-mode ' +
    'animation-iteration-count animation-name animation-play-state ' +
    'animation-timing-function appearance backdrop-filter background ' +
    'background-clip background-color background-image background-position ' +
    'background-repeat background-size block-size border border-bottom ' +
    'border-bottom-color border-bottom-left-radius border-bottom-right-radius ' +
    'border-bottom-style border-bottom-width border-collapse border-color ' +
    'border-left border-left-color border-left-style border-left-width ' +
    'border-radius border-right border-right-color border-right-style ' +
    'border-right-width border-spacing border-style border-top border-top-color ' +
    'border-top-left-radius border-top-right-radius border-top-style ' +
    'border-top-width border-width bottom box-shadow box-sizing caption-side ' +
    'clear clip-path color column-gap container container-name container-type ' +
    'content counter-increment counter-reset counter-set cursor display filter ' +
    'flex flex-basis flex-direction flex-flow flex-grow flex-shrink flex-wrap ' +
    'float font font-family font-feature-settings font-size font-style ' +
    'font-weight gap grid grid-area grid-auto-columns grid-auto-flow ' +
    'grid-auto-rows grid-column grid-column-end grid-column-start grid-row ' +
    'grid-row-end grid-row-start grid-template grid-template-areas ' +
    'grid-template-columns grid-template-rows height inline-size inset ' +
    'justify-content justify-items justify-self left letter-spacing line-height ' +
    'list-style list-style-type margin margin-block margin-bottom margin-inline ' +
    'margin-left margin-right margin-top mask mask-image mask-position ' +
    'mask-repeat mask-size max-height max-width min-height min-width opacity ' +
    'order outline outline-color outline-offset outline-style outline-width ' +
    'overflow overflow-wrap overflow-x overflow-y padding padding-block ' +
    'padding-bottom padding-inline padding-left padding-right padding-top ' +
    'place-content place-items place-self pointer-events position right rotate ' +
    'row-gap scale scroll-behavior scroll-padding scroll-padding-top scroll-padding-right ' +
    'scroll-padding-bottom scroll-padding-left scroll-padding-inline scroll-padding-block ' +
    'scroll-padding-inline-start scroll-padding-inline-end scroll-snap-align ' +
    'scroll-snap-stop scroll-snap-type table-layout text-align text-decoration text-decoration-line ' +
    'text-overflow text-transform text-underline-offset top transform ' +
    'transform-origin transition transition-delay transition-duration ' +
    'transition-property transition-timing-function translate user-select ' +
    'vertical-align visibility white-space width word-break word-spacing ' +
    'word-wrap z-index').split(' ').forEach(function (name) {
    var get = function () { return host('style', this.__element.__id, name); };
    var set = function (value) {
      host('set_style', this.__element.__id, name,
        value === null || value === undefined ? '' : String(value));
    };
    var camel = name.replace(/-([a-z])/g, function (_, letter) {
      return letter.toUpperCase();
    });
    def(S, camel, get, set);
    if (camel !== name) def(S, name, get, set);
  });
  def(S, 'cssFloat', Object.getOwnPropertyDescriptor(S, 'float').get,
    Object.getOwnPropertyDescriptor(S, 'float').set);

  // ----- HTML elements -----------------------------------------------------

  function HTMLElement() { return construct(this); }
  inherit(HTMLElement, Element);
  var H = HTMLElement.prototype;
  def(H, 'style',
    function () {
      if (!this.__style) hidden(this, '__style', new CSSStyleDeclaration(this));
      return this.__style;
    },
    function (value) { host('set_attr', this.__id, 'style', String(value)); });
  def(H, 'innerText',
    function () { return host('text', this.__id); },
    function (value) { host('set_text', this.__id, String(value)); });
  ['title', 'lang', 'dir', 'alt', 'name', 'type', 'placeholder', 'rel', 'target', 'method']
    .forEach(function (name) { reflect(H, name, name); });
  reflect(H, 'htmlFor', 'for');
  ['hreflang', 'media', 'charset', 'integrity', 'download', 'ping', 'accept',
    'autocomplete', 'min', 'max', 'step', 'pattern', 'wrap', 'label', 'loading', 'decoding',
    'sizes', 'srcset', 'as', 'content', 'scope', 'headers', 'abbr', 'coords', 'shape',
    'align', 'role', 'nonce', 'slot', 'translate', 'draggable', 'spellcheck', 'enctype',
    'poster', 'preload', 'kind', 'srclang', 'sandbox', 'allow', 'cite', 'datetime']
    .forEach(function (name) { reflect(H, name, name); });
  [['crossOrigin', 'crossorigin'], ['referrerPolicy', 'referrerpolicy'],
    ['httpEquiv', 'http-equiv'], ['useMap', 'usemap'], ['accessKey', 'accesskey'],
    ['enterKeyHint', 'enterkeyhint'], ['inputMode', 'inputmode'], ['dateTime', 'datetime'],
    ['acceptCharset', 'accept-charset'], ['formAction', 'formaction'],
    ['ariaLabel', 'aria-label'], ['ariaHidden', 'aria-hidden'],
    ['ariaExpanded', 'aria-expanded']]
    .forEach(function (pair) { reflect(H, pair[0], pair[1]); });
  ['href', 'src', 'action'].forEach(function (name) { reflectUrl(H, name); });
  ['hidden', 'disabled', 'checked', 'selected', 'required', 'multiple', 'open', 'autofocus']
    .forEach(function (name) { reflectBoolean(H, name, name); });
  reflectBoolean(H, 'readOnly', 'readonly');
  // A control's value lives where the markup has it: an input's `value`
  // attribute, a textarea's text, a select's selected option.
  function optionValue(id) {
    var value = host('attr', id, 'value');
    return value === null ? host('text', id) : value;
  }
  def(H, 'value',
    function () {
      var name = this.localName;
      if (name === 'textarea') return host('text', this.__id);
      if (name === 'select') {
        var options = host('query', this.__id, 'option', true);
        for (var i = 0; i < options.length; i++) {
          if (host('attr', options[i], 'selected') !== null) return optionValue(options[i]);
        }
        return options.length ? optionValue(options[0]) : '';
      }
      if (name === 'option') return optionValue(this.__id);
      var value = host('attr', this.__id, 'value');
      return value === null ? '' : value;
    },
    function (value) {
      var name = this.localName;
      value = value === null || value === undefined ? '' : String(value);
      if (name === 'textarea') {
        host('set_text', this.__id, value);
      } else if (name === 'select') {
        var options = host('query', this.__id, 'option', true);
        for (var i = 0; i < options.length; i++) {
          if (optionValue(options[i]) === value) host('set_attr', options[i], 'selected', '');
          else host('remove_attr', options[i], 'selected');
        }
      } else {
        host('set_attr', this.__id, 'value', value);
      }
    });
  if (typeof Proxy === 'function') {
    // `data-*` attributes, as `dataset.camelCase`.
    var dataName = function (key) {
      return 'data-' + String(key).replace(/[A-Z]/g, function (c) {
        return '-' + c.toLowerCase();
      });
    };
    def(H, 'dataset', function () {
      var id = this.__id;
      return new Proxy({}, {
        get: function (_, key) {
          if (typeof key !== 'string') return undefined;
          var value = host('attr', id, dataName(key));
          return value === null ? undefined : value;
        },
        set: function (_, key, value) {
          host('set_attr', id, dataName(key), String(value));
          return true;
        },
        has: function (_, key) {
          return typeof key === 'string' && host('attr', id, dataName(key)) !== null;
        },
        deleteProperty: function (_, key) {
          host('remove_attr', id, dataName(key));
          return true;
        }
      });
    });
  }
  H.click = function () {
    dispatch(this, new MouseEvent('click', { bubbles: true, cancelable: true }));
  };
  // The focus belongs to the user in this engine; these are accepted and
  // do nothing.
  H.focus = function () {};
  H.blur = function () {};
  H.scrollIntoView = function () {};

  // ----- fragments and the document ----------------------------------------

  function DocumentFragment() { throw new TypeError('Illegal constructor'); }
  inherit(DocumentFragment, Node);
  parentMethods(DocumentFragment.prototype);
  DocumentFragment.prototype.getElementById = function (id) {
    var all = this.querySelectorAll('[id]');
    for (var i = 0; i < all.length; i++) if (all[i].id === String(id)) return all[i];
    return null;
  };

  function Document() { throw new TypeError('Illegal constructor'); }
  inherit(Document, Node);
  var D = Document.prototype;
  parentMethods(D);
  var readyState = 'loading';
  def(D, 'readyState', function () { return readyState; });
  def(D, 'documentElement', function () {
    return elementFrom(host('first', this.__id), 'next');
  });
  def(D, 'head', function () { return this.querySelector('head'); });
  def(D, 'body', function () { return this.querySelector('body'); });
  def(D, 'title',
    function () {
      var title = this.querySelector('title');
      return title ? title.textContent.replace(/\s+/g, ' ').replace(/^ | $/g, '') : '';
    },
    function (value) {
      var title = this.querySelector('title');
      if (!title) {
        var head = this.head;
        if (!head) return;
        title = head.appendChild(this.createElement('title'));
      }
      title.textContent = String(value);
    });
  def(D, 'URL', function () { return host('url'); });
  def(D, 'documentURI', function () { return host('url'); });
  def(D, 'baseURI', function () { return host('url'); });
  def(D, 'location',
    function () { return location; },
    function (value) { host('navigate', String(value)); });
  def(D, 'defaultView', function () { return global; });
  def(D, 'currentScript', function () { return null; });
  def(D, 'cookie', function () { return ''; }, function () {});
  def(D, 'forms', function () { return this.querySelectorAll('form'); });
  def(D, 'images', function () { return this.querySelectorAll('img'); });
  def(D, 'links', function () { return this.querySelectorAll('a[href], area[href]'); });
  def(D, 'scripts', function () { return this.querySelectorAll('script'); });
  D.getElementById = function (id) { return wrap(host('by_id', String(id))); };
  D.createElement = function (name) { return wrap(host('create_element', String(name))); };
  D.createElementNS = function (_, name) { return this.createElement(name); };
  D.createTextNode = function (text) { return wrap(host('create_text', String(text))); };
  D.createComment = function (text) { return wrap(host('create_comment', String(text))); };
  D.createDocumentFragment = function () { return wrap(host('create_fragment')); };
  D.createEvent = function () { return new Event(''); };
  Event.prototype.initEvent = function (type, bubbles, cancelable) {
    this.type = String(type);
    this.bubbles = !!bubbles;
    this.cancelable = !!cancelable;
  };
  var warnedWrite = false;
  D.write = D.writeln = function () {
    // Scripts run once the document is parsed, so there is no parser left
    // to write into.
    if (!warnedWrite) host('log', 'warn', 'document.write() is not supported');
    warnedWrite = true;
  };

  var document = wrap(host('root'));

  // ----- location ----------------------------------------------------------

  var location = {};
  ['protocol', 'host', 'hostname', 'port', 'pathname', 'search', 'hash', 'origin']
    .forEach(function (name, index) {
      def(location, name, function () { return host('url_parts', '')[index]; });
    });
  def(location, 'href',
    function () { return host('url'); },
    function (value) { host('navigate', String(value)); });
  location.assign = location.replace = function (url) { host('navigate', String(url)); };
  location.reload = function () { host('navigate', host('url')); };
  location.toString = function () { return host('url'); };

  // ----- timers ------------------------------------------------------------

  var timers = [], nextTimer = 1;

  function setTimer(callback, delay, repeat, args) {
    if (typeof callback !== 'function') return 0;
    delay = +delay;
    if (!(delay > 0)) delay = 0;
    // Like browsers, intervals can't spin faster than every 4ms.
    if (repeat && delay < 4) delay = 4;
    var timer = {
      id: nextTimer++, at: clock + delay, every: repeat ? delay : -1,
      callback: callback, args: args
    };
    timers.push(timer);
    return timer.id;
  }
  function clearTimer(id) {
    for (var i = 0; i < timers.length; i++) {
      if (timers[i].id === id) {
        timers.splice(i, 1);
        return;
      }
    }
  }
  // Run what is due at `now` (ms). Returns when the next timer is due, or
  // -1 if none is left. Timers set by the callbacks wait for the next call.
  function runTimers(now) {
    if (now > clock) clock = now;
    var due = timers.filter(function (t) { return t.at <= clock; });
    due.sort(function (a, b) { return a.at - b.at || a.id - b.id; });
    for (var i = 0; i < due.length; i++) {
      var timer = due[i], at = timers.indexOf(timer);
      if (at < 0) continue; // Cleared by an earlier callback.
      if (timer.every >= 0) timer.at = clock + timer.every;
      else timers.splice(at, 1);
      try {
        timer.callback.apply(global, timer.args);
      } catch (e) {
        reportError(e);
      }
    }
    var next = -1;
    for (i = 0; i < timers.length; i++) {
      if (next < 0 || timers[i].at < next) next = timers[i].at;
    }
    return next;
  }
  function rest(args, from) { return Array.prototype.slice.call(args, from); }

  global.setTimeout = function (callback, delay) {
    return setTimer(callback, delay, false, rest(arguments, 2));
  };
  global.setInterval = function (callback, delay) {
    return setTimer(callback, delay, true, rest(arguments, 2));
  };
  global.clearTimeout = global.clearInterval = clearTimer;
  global.requestAnimationFrame = function (callback) {
    if (typeof callback !== 'function') return 0;
    return setTimer(function () { callback(clock); }, 16, false, []);
  };
  global.cancelAnimationFrame = clearTimer;
  if (typeof Promise === 'function') {
    global.queueMicrotask = function (callback) {
      Promise.resolve().then(callback).then(undefined, reportError);
    };
  }

  // ----- the window --------------------------------------------------------

  global.window = global.self = global.top = global.parent = global;
  if (typeof globalThis === 'undefined') global.globalThis = global;
  global.document = document;
  def(global, 'location',
    function () { return location; },
    function (value) { host('navigate', String(value)); });
  global.navigator = {
    userAgent: 'Mozilla/5.0 (compatible; Luma/0.1)', appName: 'Luma', vendor: '',
    platform: '', language: 'en-US', languages: ['en-US'], onLine: true,
    cookieEnabled: false
  };
  global.performance = { now: function () { return clock; }, timeOrigin: Date.now() };
  def(global, 'innerWidth', function () { return host('viewport')[0]; });
  def(global, 'innerHeight', function () { return host('viewport')[1]; });
  global.devicePixelRatio = 1;
  global.addEventListener = EventTarget.prototype.addEventListener;
  global.removeEventListener = EventTarget.prototype.removeEventListener;
  global.dispatchEvent = EventTarget.prototype.dispatchEvent;
  global.alert = function (message) {
    host('log', 'log', 'alert: ' + (arguments.length ? String(message) : ''));
  };
  global.reportError = reportError;

  global.EventTarget = EventTarget;
  // An element with an `id` is a global of that name, unless there is one.
  function Window() { throw new TypeError('Illegal constructor'); }
  inherit(Window, EventTarget);
  Object.setPrototypeOf(Window.prototype, new Proxy(EventTarget.prototype, {
    has: function (target, name) {
      return name in target || typeof name === 'string' && !!host('by_id', name);
    },
    get: function (target, name, self) {
      if (name in target || typeof name !== 'string') return Reflect.get(target, name, self);
      return wrap(host('by_id', name)) || undefined;
    }
  }));
  Object.setPrototypeOf(global, Window.prototype);
  global.Window = Window;
  // Sites tell old browsers by its absence.
  // shortcut: every shared worker fails to load, until workers are supported
  global.SharedWorker = function SharedWorker() {
    EventTarget.call(this);
    this.port = new MessageChannel().port1;
    var self = this;
    setTimer(function () { fire(self, 'error'); }, 0, false, []);
  };
  inherit(global.SharedWorker, EventTarget);
  global.Event = Event;
  global.CustomEvent = CustomEvent;
  global.MouseEvent = MouseEvent;
  global.Node = Node;
  global.CharacterData = CharacterData;
  global.Text = Text;
  global.Comment = Comment;
  global.Element = Element;
  global.HTMLElement = HTMLElement;
  global.DocumentFragment = DocumentFragment;
  global.Document = global.HTMLDocument = Document;
  global.DOMTokenList = DOMTokenList;
  global.CSSStyleDeclaration = CSSStyleDeclaration;

  // ----- errors ------------------------------------------------------------

  function DOMException(message, name) {
    this.message = message === undefined ? '' : String(message);
    this.name = name === undefined ? 'Error' : String(name);
    if (Error.captureStackTrace) Error.captureStackTrace(this, DOMException);
  }
  inherit(DOMException, Error);
  global.DOMException = DOMException;

  // ----- more events -------------------------------------------------------

  function eventClass(name, parent, fields) {
    var ctor = function (type, init) {
      parent.call(this, type, init);
      for (var key in fields) {
        this[key] = init && init[key] !== undefined ? init[key] : fields[key];
      }
    };
    inherit(ctor, parent);
    global[name] = ctor;
    return ctor;
  }
  var UIEvent = eventClass('UIEvent', Event, { detail: 0, view: null });
  eventClass('FocusEvent', UIEvent, { relatedTarget: null });
  eventClass('InputEvent', UIEvent, { data: null, inputType: '', isComposing: false });
  var KeyboardEvent = eventClass('KeyboardEvent', UIEvent, {
    key: '', code: '', altKey: false, ctrlKey: false, metaKey: false, shiftKey: false,
    repeat: false, keyCode: 0, which: 0
  });
  var PointerEvent = eventClass('PointerEvent', MouseEvent, {
    pointerId: 1, pointerType: 'mouse', isPrimary: true, width: 1, height: 1, pressure: 0
  });
  eventClass('WheelEvent', MouseEvent, { deltaX: 0, deltaY: 0, deltaZ: 0, deltaMode: 0 });
  eventClass('TransitionEvent', Event, { propertyName: '', elapsedTime: 0 });
  eventClass('AnimationEvent', Event, { animationName: '', elapsedTime: 0 });
  var MessageEvent = eventClass('MessageEvent', Event, {
    data: null, origin: '', source: null, ports: []
  });
  var ErrorEvent = eventClass('ErrorEvent', Event, {
    message: '', filename: '', lineno: 0, colno: 0, error: null
  });
  eventClass('PopStateEvent', Event, { state: null });
  eventClass('HashChangeEvent', Event, { oldURL: '', newURL: '' });
  eventClass('ProgressEvent', Event, { lengthComputable: false, loaded: 0, total: 0 });
  eventClass('StorageEvent', Event, { key: null, oldValue: null, newValue: null });
  var MediaQueryListEvent = eventClass('MediaQueryListEvent', Event, {
    matches: false, media: ''
  });
  eventClass('CloseEvent', Event, { code: 0, reason: '', wasClean: false });
  eventClass('SubmitEvent', Event, { submitter: null });
  eventClass('ToggleEvent', Event, { oldState: '', newState: '' });
  eventClass('PageTransitionEvent', Event, { persisted: false });
  eventClass('CompositionEvent', UIEvent, { data: '' });
  eventClass('ClipboardEvent', Event, { clipboardData: null });
  eventClass('DragEvent', MouseEvent, { dataTransfer: null });

  // Uncaught errors in callbacks reach `window.onerror` listeners first.
  var reporting = false;
  var plainReport = reportError;
  reportError = function (error) {
    if (reporting) return plainReport(error);
    reporting = true;
    var cancelled = false;
    try {
      var event = new ErrorEvent('error', {
        cancelable: true, error: error,
        message: error && error.message !== undefined ? String(error.message) : String(error)
      });
      cancelled = !dispatch(global, event);
    } catch (e) { /* the report below still happens */ }
    reporting = false;
    if (!cancelled) plainReport(error);
  };
  global.reportError = reportError;

  function later(callback) {
    setTimer(callback, 0, false, []);
  }
  function fire(target, type, init) {
    try {
      return dispatch(target, new Event(type, init));
    } catch (e) {
      reportError(e);
      return true;
    }
  }

  // ----- mutation observers and insertion hooks ----------------------------

  var rawHost = host;
  var mutationObservers = [];
  var pendingDelivery = false;

  function MutationObserver(callback) {
    hidden(this, '__callback', callback);
    hidden(this, '__targets', []);
    hidden(this, '__records', []);
  }
  MutationObserver.prototype.observe = function (target, options) {
    asNode(target);
    options = options || {};
    for (var i = 0; i < this.__targets.length; i++) {
      if (this.__targets[i].node === target) {
        this.__targets[i].options = options;
        return;
      }
    }
    this.__targets.push({ node: target, options: options });
    if (mutationObservers.indexOf(this) < 0) mutationObservers.push(this);
  };
  MutationObserver.prototype.disconnect = function () {
    this.__targets.length = 0;
    this.__records.length = 0;
    var at = mutationObservers.indexOf(this);
    if (at >= 0) mutationObservers.splice(at, 1);
  };
  MutationObserver.prototype.takeRecords = function () {
    return this.__records.splice(0, this.__records.length);
  };
  global.MutationObserver = MutationObserver;

  function deliverMutations() {
    pendingDelivery = false;
    var observers = mutationObservers.slice();
    for (var i = 0; i < observers.length; i++) {
      var records = observers[i].takeRecords();
      if (!records.length) continue;
      try {
        observers[i].__callback.call(observers[i], records, observers[i]);
      } catch (e) {
        reportError(e);
      }
    }
  }
  function isInside(id, ancestor) {
    for (; id !== null; id = rawHost('parent', id)) if (id === ancestor) return true;
    return false;
  }
  function record(type, targetId, fields) {
    for (var i = 0; i < mutationObservers.length; i++) {
      var observer = mutationObservers[i];
      for (var j = 0; j < observer.__targets.length; j++) {
        var entry = observer.__targets[j], options = entry.options;
        var wanted = type === 'childList' ? options.childList
          : type === 'attributes'
            ? (options.attributes || options.attributeFilter || options.attributeOldValue)
          : (options.characterData || options.characterDataOldValue);
        if (!wanted) continue;
        if (type === 'attributes' && options.attributeFilter &&
            options.attributeFilter.indexOf(fields.attributeName) < 0) continue;
        if (entry.node.__id !== targetId &&
            !(options.subtree && isInside(targetId, entry.node.__id))) continue;
        var item = {
          type: type, target: wrap(targetId), addedNodes: [], removedNodes: [],
          previousSibling: null, nextSibling: null, attributeName: null,
          attributeNamespace: null, oldValue: null
        };
        for (var key in fields) item[key] = fields[key];
        observer.__records.push(item);
        if (!pendingDelivery) {
          pendingDelivery = true;
          if (typeof Promise === 'function') Promise.resolve().then(deliverMutations);
          else later(deliverMutations);
        }
        break;
      }
    }
  }

  // Every change to the document goes through here, so observers, custom
  // elements and inserted scripts hear of it.
  host = function (op, a, b, c) {
    if (op === 'insert') {
      var oldParent = rawHost('parent', b);
      rawHost(op, a, b, c);
      if (oldParent !== null) left(oldParent, b);
      if (mutationObservers.length) record('childList', a, { addedNodes: [wrap(b)] });
      entered(b, true);
      return undefined;
    }
    if (op === 'remove') {
      var parent = rawHost('parent', a);
      rawHost(op, a);
      if (parent !== null) left(parent, a);
      return undefined;
    }
    if (op === 'set_attr' || op === 'remove_attr' || op === 'set_style') {
      var name = op === 'set_style' ? 'style' : String(b).toLowerCase();
      var watching = mutationObservers.length || customNames.length;
      var old = watching ? rawHost('attr', a, name) : null;
      var result = op === 'remove_attr' ? rawHost(op, a, b) : rawHost(op, a, b, c);
      if (mutationObservers.length) {
        record('attributes', a, { attributeName: name, oldValue: old });
      }
      if (customNames.length) attributeChanged(a, name, old);
      if (name === 'src' || name === 'href') resourceChanged(a);
      return result;
    }
    if (op === 'set_text' || op === 'set_html') {
      var kind = rawHost('kind', a);
      if (kind === 3 || kind === 8) {
        var before = mutationObservers.length ? rawHost('text', a) : null;
        rawHost(op, a, b);
        if (mutationObservers.length) record('characterData', a, { oldValue: before });
        return undefined;
      }
      var removed = mutationObservers.length || customNames.length
        ? rawHost('children', a) : [];
      rawHost(op, a, b);
      var i;
      for (i = 0; i < removed.length; i++) exited(removed[i]);
      var added = rawHost('children', a);
      if (mutationObservers.length) {
        record('childList', a, { addedNodes: wrapAll(added), removedNodes: wrapAll(removed) });
      }
      // Scripts in parsed markup (`innerHTML`) don't run.
      for (i = 0; i < added.length; i++) entered(added[i], false);
      return undefined;
    }
    switch (arguments.length) {
      case 1: return rawHost(op);
      case 2: return rawHost(op, a);
      case 3: return rawHost(op, a, b);
      default: return rawHost.apply(null, arguments);
    }
  };
  function left(parentId, id) {
    if (mutationObservers.length) record('childList', parentId, { removedNodes: [wrap(id)] });
    exited(id);
  }
  function connected(id) {
    for (var parent = rawHost('parent', id); parent !== null; parent = rawHost('parent', id)) {
      id = parent;
    }
    return rawHost('kind', id) === 9;
  }
  // The elements at and below `id` matching `selector`.
  function within(id, selector) {
    var kind = rawHost('kind', id);
    if (kind !== 1 && kind !== 11) return [];
    var found = rawHost('query', id, selector, true);
    if (kind === 1 && rawHost('matches', id, selector)) found.unshift(id);
    return found;
  }
  // A node (with its subtree) was put somewhere.
  function entered(id, runScripts) {
    if (rawHost('kind', id) !== 1 || !connected(id)) return;
    var i, found;
    if (customNames.length) {
      found = within(id, customSelector);
      for (i = 0; i < found.length; i++) {
        var element = upgrade(found[i]);
        if (constructing.indexOf(element) < 0) callback(element, 'connectedCallback', []);
      }
    }
    if (runScripts) {
      found = within(id, 'script');
      for (i = 0; i < found.length; i++) runInserted(wrap(found[i]));
    }
    found = within(id, 'img[src], link[href]');
    for (i = 0; i < found.length; i++) resourceChanged(found[i]);
  }
  // A node (with its subtree) was taken out of the document.
  function exited(id) {
    if (!customNames.length || rawHost('kind', id) !== 1) return;
    var found = within(id, customSelector);
    for (var i = 0; i < found.length; i++) {
      if (wrappers[found[i]]) callback(wrappers[found[i]], 'disconnectedCallback', []);
    }
  }

  // ----- custom elements ---------------------------------------------------

  var customNames = [], customSelector = '', registry = {}, definedWaiters = {};
  var upgrading = null;
  // Elements whose constructors are running: they hear that they are
  // connected once they are made, not before.
  var constructing = [];

  function callback(element, name, args) {
    var method = element[name];
    if (typeof method !== 'function') return;
    try {
      method.apply(element, args);
    } catch (e) {
      reportError(e);
    }
  }
  function isRegistered(name) {
    return Object.prototype.hasOwnProperty.call(registry, name);
  }
  // Make the element `id` an instance of its registered class.
  function upgrade(id) {
    var element = wrap(id), name = rawHost('name', id);
    if (element.__upgraded || !isRegistered(name)) return element;
    hidden(element, '__upgraded', true);
    var definition = registry[name];
    upgrading = element;
    constructing.push(element);
    try {
      new definition.constructor();
    } catch (e) {
      reportError(e);
    }
    constructing.pop();
    upgrading = null;
    var observed = definition.observed;
    for (var i = 0; i < observed.length; i++) {
      var value = rawHost('attr', id, observed[i]);
      if (value !== null) {
        callback(element, 'attributeChangedCallback', [observed[i], null, value, null]);
      }
    }
    return element;
  }
  function attributeChanged(id, name, old) {
    var element = wrappers[id];
    if (!element || !element.__upgraded) return;
    var definition = registry[rawHost('name', id)];
    if (definition && definition.observed.indexOf(name) >= 0) {
      callback(element, 'attributeChangedCallback',
        [name, old, rawHost('attr', id, name), null]);
    }
  }
  global.customElements = {
    define: function (name, constructor) {
      name = String(name);
      if (!/^[a-z][a-z0-9._]*-[a-z0-9._-]*$/.test(name)) {
        throw new DOMException("'" + name + "' is not a valid custom element name",
          'SyntaxError');
      }
      if (isRegistered(name)) {
        throw new DOMException("'" + name + "' has already been defined", 'NotSupportedError');
      }
      if (typeof constructor !== 'function') throw new TypeError('The constructor is not one');
      var observed = [];
      try {
        observed = (constructor.observedAttributes || []).map(function (a) {
          return String(a).toLowerCase();
        });
      } catch (e) {
        reportError(e);
      }
      registry[name] = { constructor: constructor, observed: observed };
      customNames.push(name);
      customSelector = customNames.join(',');
      var existing = rawHost('query', rawHost('root'), name, true);
      for (var i = 0; i < existing.length; i++) {
        callback(upgrade(existing[i]), 'connectedCallback', []);
      }
      var waiters = definedWaiters[name];
      if (waiters) {
        delete definedWaiters[name];
        for (i = 0; i < waiters.length; i++) waiters[i](constructor);
      }
    },
    get: function (name) {
      return isRegistered(name) ? registry[name].constructor : undefined;
    },
    getName: function (constructor) {
      for (var i = 0; i < customNames.length; i++) {
        if (registry[customNames[i]].constructor === constructor) return customNames[i];
      }
      return null;
    },
    whenDefined: function (name) {
      name = String(name);
      if (isRegistered(name)) return Promise.resolve(registry[name].constructor);
      return new Promise(function (resolve) {
        (definedWaiters[name] || (definedWaiters[name] = [])).push(resolve);
      });
    },
    upgrade: function (root) {
      if (!customNames.length) return;
      var found = within(asNode(root).__id, customSelector);
      for (var i = 0; i < found.length; i++) upgrade(found[i]);
    }
  };
  // `new MyElement()`, and `super()` in a custom element's constructor.
  function construct(self) {
    var proto = Object.getPrototypeOf(self), element = upgrading;
    upgrading = null;
    if (!element) {
      var name = global.customElements.getName(self.constructor);
      if (name === null) throw new TypeError('Illegal constructor');
      element = wrap(rawHost('create_element', name));
      hidden(element, '__upgraded', true);
    }
    Object.setPrototypeOf(element, proto);
    return element;
  }

  // ----- element classes by tag --------------------------------------------

  var tagClasses = {
    a: 'Anchor', area: 'Area', audio: 'Audio', base: 'Base', body: 'Body', br: 'BR',
    button: 'Button', canvas: 'Canvas', caption: 'TableCaption', col: 'TableCol',
    colgroup: 'TableCol', data: 'Data', datalist: 'DataList', details: 'Details',
    dialog: 'Dialog', div: 'Div', dl: 'DList', embed: 'Embed', fieldset: 'FieldSet',
    form: 'Form', h1: 'Heading', h2: 'Heading', h3: 'Heading', h4: 'Heading',
    h5: 'Heading', h6: 'Heading', head: 'Head', hr: 'HR', html: 'Html', iframe: 'IFrame',
    img: 'Image', input: 'Input', label: 'Label', legend: 'Legend', li: 'LI', link: 'Link',
    map: 'Map', meta: 'Meta', meter: 'Meter', ol: 'OList', optgroup: 'OptGroup',
    option: 'Option', output: 'Output', p: 'Paragraph', picture: 'Picture', pre: 'Pre',
    progress: 'Progress', q: 'Quote', blockquote: 'Quote', script: 'Script',
    select: 'Select', slot: 'Slot', source: 'Source', span: 'Span', style: 'Style',
    table: 'Table', tbody: 'TableSection', thead: 'TableSection', tfoot: 'TableSection',
    td: 'TableCell', th: 'TableCell', template: 'Template', textarea: 'TextArea',
    time: 'Time', title: 'Title', tr: 'TableRow', track: 'Track', ul: 'UList',
    video: 'Video'
  };
  var tagPrototypes = {};
  (function () {
    var made = {};
    for (var tag in tagClasses) {
      var name = 'HTML' + tagClasses[tag] + 'Element';
      if (!made[name]) {
        made[name] = function () { return construct(this); };
        inherit(made[name], HTMLElement);
        global[name] = made[name];
      }
      tagPrototypes[tag] = made[name].prototype;
    }
    global.HTMLUnknownElement = function () { return construct(this); };
    inherit(global.HTMLUnknownElement, HTMLElement);
  })();
  // Properties defined for every element above that only some have: pages
  // look for them with `in`, and custom elements use the same names.
  var owners = {
    alt: 'area img input', placeholder: 'input textarea', rel: 'a area form link',
    name: 'a button embed fieldset form iframe img input map meta output select slot textarea details',
    type: 'a button embed input li link ol output script select source style textarea ul fieldset',
    target: 'a area base form', method: 'form', htmlFor: 'label output', hreflang: 'a link',
    media: 'link source style meta', charset: 'script a link meta', integrity: 'link script',
    download: 'a area', ping: 'a area', accept: 'input', step: 'input', pattern: 'input',
    autocomplete: 'form input select textarea', min: 'input meter', max: 'input meter progress',
    wrap: 'textarea', label: 'optgroup option track', loading: 'iframe img', decoding: 'img',
    sizes: 'img source link', srcset: 'img source', as: 'link', content: 'meta',
    scope: 'th', headers: 'td', abbr: 'td', coords: 'a area', shape: 'a area',
    align: 'div p h1 table td tr tbody col caption img hr iframe embed input legend',
    enctype: 'form', poster: 'video', preload: 'audio video', kind: 'track', srclang: 'track',
    sandbox: 'iframe', allow: 'iframe', cite: 'q', datetime: '', dateTime: 'time',
    crossOrigin: 'img link script audio video', httpEquiv: 'meta', useMap: 'img',
    referrerPolicy: 'a area img iframe link script', acceptCharset: 'form',
    formAction: 'button input', href: 'a area base link', action: 'form',
    src: 'img script iframe input embed audio video source track',
    disabled: 'button fieldset input optgroup option select textarea link style',
    checked: 'input', selected: 'option', required: 'input select textarea',
    multiple: 'input select', open: 'details dialog', readOnly: 'input textarea',
    value: 'button input li meter option output progress select textarea data'
  };
  Object.keys(owners).forEach(function (property) {
    var descriptor = Object.getOwnPropertyDescriptor(H, property);
    delete H[property];
    owners[property].split(' ').forEach(function (tag) {
      if (tag) Object.defineProperty(tagPrototypes[tag], property, descriptor);
    });
  });

  // Handlers as properties (`el.onclick = f`), which are also the
  // attributes. `<body>` stands in for the window for the window's own.
  function handlerProperty(target, type, store) {
    var name = 'on' + type;
    def(target, name, function () {
      var self = store || this, set = self && self.__on;
      if (set && name in set) return set[name];
      return attributeHandler(self === global ? document.body : self, type);
    }, function (value) {
      var self = store || this;
      if (!self.__on) hidden(self, '__on', {});
      self.__on[name] = typeof value === 'function' ? value : null;
    });
  }
  ('abort animationend animationiteration animationstart auxclick beforeinput blur cancel ' +
    'canplay change click close contextmenu cuechange dblclick drag dragend dragenter ' +
    'dragleave dragover dragstart drop durationchange ended error focus formdata input ' +
    'invalid keydown keypress keyup load loadeddata loadedmetadata loadstart mousedown ' +
    'mouseenter mouseleave mousemove mouseout mouseover mouseup pause play playing ' +
    'pointercancel pointerdown pointerenter pointerleave pointermove pointerout pointerover ' +
    'pointerup progress ratechange reset resize scroll scrollend select submit timeupdate ' +
    'toggle transitionend volumechange waiting ' +
    'wheel').split(' ').forEach(function (type) {
    handlerProperty(H, type);
    handlerProperty(D, type);
    if (!/^(blur|error|focus|load|resize|scroll)$/.test(type)) handlerProperty(global, type, global);
  });
  def(D, 'onreadystatechange', function () { return this.__onready || null; },
    function (value) { hidden(this, '__onready', value); });
  ('blur error focus load resize scroll beforeunload hashchange message messageerror offline ' +
    'online pagehide pageshow popstate storage unhandledrejection unload')
    .split(' ').forEach(function (type) {
      handlerProperty(global, type, global);
      handlerProperty(tagPrototypes.body, type, global);
    });

  function SVGElement() { throw new TypeError('Illegal constructor'); }
  inherit(SVGElement, HTMLElement);
  global.SVGElement = global.SVGGraphicsElement = SVGElement;
  SVGElement.prototype.createSVGRect = function () { return new DOMRect(); };
  // Pages only test for these; `<a>` in a drawing is an HTML one here.
  ['SVG', 'A', 'G', 'Path', 'Circle', 'Rect', 'Line', 'Polyline', 'Polygon', 'Ellipse', 'Text',
    'Use', 'Image'].forEach(function (name) {
    var type = function () { throw new TypeError('Illegal constructor'); };
    inherit(type, SVGElement);
    Object.defineProperty(type, Symbol.hasInstance, { value: function (value) {
      return value instanceof SVGElement && value.localName === name.toLowerCase();
    } });
    global['SVG' + name + 'Element'] = type;
  });
  ('svg g path circle rect line polyline polygon ellipse text tspan defs use symbol ' +
    'clippath mask pattern lineargradient radialgradient stop image marker filter ' +
    'foreignobject').split(' ').forEach(function (tag) {
    tagPrototypes[tag] = SVGElement.prototype;
  });
  // SMIL animation elements. Scripts start `begin="indefinite"`
  // animations with `beginElement()`. Luma doesn't play the frames in
  // between: once the duration has passed, an animation that holds its
  // end (`fill="freeze"`) sets the attribute to its final value.
  function SVGAnimationElement() { throw new TypeError('Illegal constructor'); }
  inherit(SVGAnimationElement, SVGElement);
  var SA = SVGAnimationElement.prototype;
  function clockMs(text) {
    var m = /^\s*([\d.]+)\s*(ms|s|min|h)?\s*$/.exec(text || '');
    if (!m) return 0;
    var n = parseFloat(m[1]);
    return m[2] === 'ms' ? n : m[2] === 'min' ? n * 60000 : m[2] === 'h' ? n * 3600000 : n * 1000;
  }
  function finishAnimation(el, run) {
    if (el.__run !== run) return;
    var target = el.parentElement, name = el.getAttribute('attributeName');
    if (target && name && el.getAttribute('fill') === 'freeze') {
      var values = el.getAttribute('values');
      var last = values !== null
        ? values.split(';').map(function (v) { return v.replace(/^\s+|\s+$/g, ''); })
          .filter(function (v) { return v !== ''; }).pop()
        : el.getAttribute('to');
      if (last !== undefined && last !== null) target.setAttribute(name, last);
    }
    fire(el, 'endEvent');
  }
  SA.beginElementAt = function (offset) {
    var el = this, run = (el.__run || 0) + 1;
    hidden(el, '__run', run);
    var delay = Math.max(0, (+offset || 0) * 1000);
    setTimer(function () {
      fire(el, 'beginEvent');
      setTimer(function () { finishAnimation(el, run); }, clockMs(el.getAttribute('dur')),
        false, []);
    }, delay, false, []);
  };
  SA.beginElement = function () { this.beginElementAt(0); };
  SA.endElementAt = function (offset) {
    var el = this, run = el.__run;
    setTimer(function () { finishAnimation(el, run); }, Math.max(0, (+offset || 0) * 1000),
      false, []);
  };
  SA.endElement = function () { this.endElementAt(0); };
  SA.getStartTime = SA.getCurrentTime = function () { return clock / 1000; };
  SA.getSimpleDuration = function () { return clockMs(this.getAttribute('dur')) / 1000; };
  def(SA, 'targetElement', function () { return this.parentElement; });
  global.SVGAnimationElement = SVGAnimationElement;
  ['animate', 'set', 'animatetransform', 'animatemotion'].forEach(function (tag) {
    tagPrototypes[tag] = SA;
  });
  global.SVGAnimateElement = global.SVGSetElement = global.SVGAnimateTransformElement =
    global.SVGAnimateMotionElement = SVGAnimationElement;

  prototypeFor = function (name) {
    var lower = name.toLowerCase();
    return Object.prototype.hasOwnProperty.call(tagPrototypes, lower)
      ? tagPrototypes[lower] : HTMLElement.prototype;
  };

  // ----- geometry and computed style ---------------------------------------

  function DOMRect(x, y, width, height) {
    this.x = +x || 0;
    this.y = +y || 0;
    this.width = +width || 0;
    this.height = +height || 0;
    this.left = this.x;
    this.top = this.y;
    this.right = this.x + this.width;
    this.bottom = this.y + this.height;
  }
  DOMRect.prototype.toJSON = function () {
    return {
      x: this.x, y: this.y, width: this.width, height: this.height,
      top: this.top, right: this.right, bottom: this.bottom, left: this.left
    };
  };
  global.DOMRect = global.DOMRectReadOnly = DOMRect;

  function isRoot(element) {
    var name = element.localName;
    return name === 'html' || name === 'body';
  }
  E.getBoundingClientRect = function () {
    var r = host('rect', this.__id);
    return r ? new DOMRect(r[0], r[1], r[2], r[3]) : new DOMRect(0, 0, 0, 0);
  };
  E.getClientRects = function () {
    var r = host('rect', this.__id);
    return r ? [new DOMRect(r[0], r[1], r[2], r[3])] : [];
  };
  ['offsetLeft', 'offsetTop', 'offsetWidth', 'offsetHeight', 'clientLeft', 'clientTop',
    'clientWidth', 'clientHeight'].forEach(function (name, index) {
    def(E, name, function () {
      // The root element's client size is the viewport's.
      if (index >= 6 && this.localName === 'html') return host('viewport')[index - 6];
      var box = host('box', this.__id);
      return box ? Math.round(box[index]) : 0;
    });
  });
  def(E, 'offsetParent', function () { return wrap(host('offset_parent', this.__id)); });
  // The root elements stand for the viewport; other elements scroll
  // their own contents.
  def(E, 'scrollWidth', function () {
    return Math.round(isRoot(this) ? host('doc_size')[0] : host('el_scroll', this.__id)[2]);
  });
  def(E, 'scrollHeight', function () {
    return Math.round(isRoot(this) ? host('doc_size')[1] : host('el_scroll', this.__id)[3]);
  });
  def(E, 'scrollLeft',
    function () { return isRoot(this) ? host('scroll')[0] : host('el_scroll', this.__id)[0]; },
    function (value) { this.scrollTo(+value, undefined); });
  def(E, 'scrollTop',
    function () { return isRoot(this) ? host('scroll')[1] : host('el_scroll', this.__id)[1]; },
    function (value) { this.scrollTo(undefined, +value); });
  E.scrollTo = E.scroll = function (x, y) {
    if (x && typeof x === 'object') {
      y = x.top;
      x = x.left;
    }
    var at = isRoot(this) ? host('scroll') : host('el_scroll', this.__id);
    x = x === undefined || isNaN(+x) ? at[0] : +x;
    y = y === undefined || isNaN(+y) ? at[1] : +y;
    if (isRoot(this)) scrollTo(x, y);
    else {
      host('el_scroll_to', this.__id, x, y);
      var now = host('el_scroll', this.__id);
      if (now[0] !== at[0] || now[1] !== at[1]) scrolledByScript(this);
    }
  };
  E.scrollBy = function (x, y) {
    if (x && typeof x === 'object') {
      y = x.top;
      x = x.left;
    }
    var at = isRoot(this) ? host('scroll') : host('el_scroll', this.__id);
    this.scrollTo(at[0] + (+x || 0), at[1] + (+y || 0));
  };
  H.scrollIntoView = function () {
    var r = host('rect', this.__id);
    if (r) scrollTo(host('scroll')[0], host('scroll')[1] + r[1]);
  };
  E.getAnimations = function () { return []; };
  E.setPointerCapture = E.releasePointerCapture = function () {};
  E.hasPointerCapture = function () { return false; };
  E.getAttributeNS = function (_, name) { return this.getAttribute(name); };
  E.setAttributeNS = function (_, name, value) {
    // `xlink:href` and friends are stored by their local name.
    this.setAttribute(String(name).replace(/^[a-z]+:/i, ''), value);
  };
  E.removeAttributeNS = function (_, name) { this.removeAttribute(name); };
  E.hasAttributeNS = function (_, name) { return this.hasAttribute(name); };
  def(E, 'namespaceURI', function () {
    return this instanceof SVGElement ? 'http://www.w3.org/2000/svg'
      : 'http://www.w3.org/1999/xhtml';
  });
  def(E, 'shadowRoot', function () { return null; });
  def(H, 'tabIndex',
    function () {
      var value = parseInt(host('attr', this.__id, 'tabindex'), 10);
      if (!isNaN(value)) return value;
      return /^(a|button|input|select|textarea)$/.test(this.localName) ? 0 : -1;
    },
    function (value) { host('set_attr', this.__id, 'tabindex', String(value | 0)); });
  def(H, 'isContentEditable', function () { return false; });
  ['width', 'height'].forEach(function (name, index) {
    def(H, name,
      function () {
        var value = parseInt(host('attr', this.__id, name), 10);
        if (!isNaN(value)) return value;
        var box = host('box', this.__id);
        return box ? Math.round(box[2 + index]) : 0;
      },
      function (value) { host('set_attr', this.__id, name, String(value)); });
  });

  // `getComputedStyle(element)`: computed values, read on demand.
  function ComputedStyle(element) { hidden(this, '__element', element); }
  var CS = ComputedStyle.prototype = Object.create(S);
  CS.getPropertyValue = function (name) {
    return host('computed', this.__element.__id, String(name));
  };
  CS.setProperty = CS.removeProperty = function () {
    throw new DOMException('Computed styles are read-only', 'NoModificationAllowedError');
  };
  def(CS, 'cssText', function () { return ''; });
  Object.getOwnPropertyNames(S).forEach(function (name) {
    var descriptor = Object.getOwnPropertyDescriptor(S, name);
    if (!descriptor.get || name === 'cssText') return;
    var css = name === 'cssFloat' ? 'float'
      : name.replace(/[A-Z]/g, function (c) { return '-' + c.toLowerCase(); });
    def(CS, name, function () { return host('computed', this.__element.__id, css); });
  });
  global.getComputedStyle = function (element) {
    if (!(element instanceof Element)) throw new TypeError('The value is not an Element');
    return new ComputedStyle(element);
  };

  // ----- the viewport ------------------------------------------------------

  // Scrolling by script fires `scroll` on the next frame, once however
  // often it scrolled in between (CSSOM View §13.1 "run the scroll
  // steps"): on the element, or on the document for the viewport.
  var scrollPending = [];
  function scrolledByScript(target) {
    if (scrollPending.indexOf(target) >= 0) return;
    scrollPending.push(target);
    if (scrollPending.length === 1) {
      setTimer(function () {
        var targets = scrollPending.splice(0, scrollPending.length);
        for (var i = 0; i < targets.length; i++) {
          if (targets[i] === document) fire(document, 'scroll', { bubbles: true });
          else fire(targets[i], 'scroll');
        }
        checkViewObservers();
      }, 16, false, []);
    }
  }
  function scrollTo(x, y) {
    var before = host('scroll');
    host('scroll_to', +x || 0, +y || 0);
    var after = host('scroll');
    if (after[0] !== before[0] || after[1] !== before[1]) scrolledByScript(document);
  }
  global.scrollTo = global.scroll = function (x, y) {
    if (x && typeof x === 'object') {
      var at = host('scroll');
      scrollTo(x.left === undefined ? at[0] : x.left, x.top === undefined ? at[1] : x.top);
    } else {
      scrollTo(x, y);
    }
  };
  global.scrollBy = function (x, y) {
    var at = host('scroll');
    if (x && typeof x === 'object') scrollTo(at[0] + (+x.left || 0), at[1] + (+x.top || 0));
    else scrollTo(at[0] + (+x || 0), at[1] + (+y || 0));
  };
  ['scrollX', 'pageXOffset'].forEach(function (name) {
    def(global, name, function () { return host('scroll')[0]; });
  });
  ['scrollY', 'pageYOffset'].forEach(function (name) {
    def(global, name, function () { return host('scroll')[1]; });
  });
  def(global, 'outerWidth', function () { return host('viewport')[0]; });
  def(global, 'outerHeight', function () { return host('viewport')[1]; });
  global.screenX = global.screenY = global.screenLeft = global.screenTop = 0;
  // The screen is not known; the viewport stands in for it.
  var screen = { colorDepth: 24, pixelDepth: 24, orientation: { type: 'landscape-primary', angle: 0 } };
  ['width', 'availWidth'].forEach(function (name) {
    def(screen, name, function () { return host('viewport')[0]; });
  });
  ['height', 'availHeight'].forEach(function (name) {
    def(screen, name, function () { return host('viewport')[1]; });
  });
  global.screen = screen;
  var visualViewport = Object.create(EventTarget.prototype);
  def(visualViewport, 'width', function () { return host('viewport')[0]; });
  def(visualViewport, 'height', function () { return host('viewport')[1]; });
  visualViewport.scale = 1;
  visualViewport.offsetLeft = visualViewport.offsetTop = 0;
  def(visualViewport, 'pageLeft', function () { return host('scroll')[0]; });
  def(visualViewport, 'pageTop', function () { return host('scroll')[1]; });
  global.visualViewport = visualViewport;

  var mediaLists = [];
  function MediaQueryList(query) {
    this.media = query;
    hidden(this, '__last', host('media', query));
    this.onchange = null;
  }
  inherit(MediaQueryList, EventTarget);
  def(MediaQueryList.prototype, 'matches', function () { return host('media', this.media); });
  MediaQueryList.prototype.addListener = function (listener) {
    this.addEventListener('change', listener);
  };
  MediaQueryList.prototype.removeListener = function (listener) {
    this.removeEventListener('change', listener);
  };
  global.MediaQueryList = MediaQueryList;
  global.matchMedia = function (query) {
    var list = new MediaQueryList(String(query));
    mediaLists.push(list);
    return list;
  };
  function checkMedia() {
    for (var i = 0; i < mediaLists.length; i++) {
      var list = mediaLists[i], now = list.matches;
      if (now === list.__last) continue;
      list.__last = now;
      try {
        dispatch(list, new MediaQueryListEvent('change', { matches: now, media: list.media }));
      } catch (e) {
        reportError(e);
      }
    }
  }

  // ----- intersection and resize observers ---------------------------------

  var viewObservers = [];

  function IntersectionObserver(callback, options) {
    hidden(this, '__callback', callback);
    hidden(this, '__entries', []);
    options = options || {};
    this.root = options.root || null;
    this.rootMargin = options.rootMargin || '0px';
    var thresholds = options.threshold === undefined ? [0] : [].concat(options.threshold);
    this.thresholds = thresholds;
    var margin = String(this.rootMargin).split(/\s+/).map(function (part) {
      return /%$/.test(part) ? 0 : parseFloat(part) || 0;
    });
    hidden(this, '__margin', [
      margin[0] || 0,
      margin.length > 1 ? margin[1] : margin[0] || 0,
      margin.length > 2 ? margin[2] : margin[0] || 0,
      margin.length > 3 ? margin[3] : (margin.length > 1 ? margin[1] : margin[0] || 0)
    ]);
  }
  IntersectionObserver.prototype.observe = function (target) {
    if (!(target instanceof Element)) throw new TypeError('The value is not an Element');
    for (var i = 0; i < this.__entries.length; i++) {
      if (this.__entries[i].target === target) return;
    }
    this.__entries.push({ target: target, state: null });
    if (viewObservers.indexOf(this) < 0) viewObservers.push(this);
  };
  IntersectionObserver.prototype.unobserve = function (target) {
    for (var i = 0; i < this.__entries.length; i++) {
      if (this.__entries[i].target === target) this.__entries.splice(i, 1);
    }
  };
  IntersectionObserver.prototype.disconnect = function () {
    this.__entries.length = 0;
    var at = viewObservers.indexOf(this);
    if (at >= 0) viewObservers.splice(at, 1);
  };
  IntersectionObserver.prototype.takeRecords = function () { return []; };
  IntersectionObserver.prototype.__check = function () {
    var size = host('viewport'), m = this.__margin, changes = [];
    var root = { left: -m[3], top: -m[0], right: size[0] + m[1], bottom: size[1] + m[2] };
    if (this.root instanceof Element) {
      var rr = host('rect', this.root.__id);
      if (rr) {
        root = {
          left: rr[0] - m[3], top: rr[1] - m[0],
          right: rr[0] + rr[2] + m[1], bottom: rr[1] + rr[3] + m[2]
        };
      }
    }
    for (var i = 0; i < this.__entries.length; i++) {
      var entry = this.__entries[i], r = host('rect', entry.target.__id);
      var bounds = r ? new DOMRect(r[0], r[1], r[2], r[3]) : new DOMRect(0, 0, 0, 0);
      var left = Math.max(bounds.left, root.left), top = Math.max(bounds.top, root.top);
      var right = Math.min(bounds.right, root.right), bottom = Math.min(bounds.bottom, root.bottom);
      var hit = !!r && right >= left && bottom >= top;
      var area = bounds.width * bounds.height;
      var ratio = !hit ? 0 : area > 0 ? ((right - left) * (bottom - top)) / area : 1;
      // Which threshold has been reached, so crossing one is a change.
      var step = -1;
      for (var t = 0; t < this.thresholds.length; t++) {
        if (hit && ratio >= this.thresholds[t]) step = t;
      }
      var state = (hit ? 'in' : 'out') + step;
      if (state === entry.state) continue;
      entry.state = state;
      changes.push({
        target: entry.target, isIntersecting: hit, intersectionRatio: ratio,
        boundingClientRect: bounds, time: clock,
        intersectionRect: hit ? new DOMRect(left, top, right - left, bottom - top)
          : new DOMRect(0, 0, 0, 0),
        rootBounds: new DOMRect(root.left, root.top, root.right - root.left,
          root.bottom - root.top)
      });
    }
    return changes;
  };
  global.IntersectionObserver = IntersectionObserver;

  function ResizeObserver(callback) {
    hidden(this, '__callback', callback);
    hidden(this, '__entries', []);
  }
  ResizeObserver.prototype.observe = IntersectionObserver.prototype.observe;
  ResizeObserver.prototype.unobserve = IntersectionObserver.prototype.unobserve;
  ResizeObserver.prototype.disconnect = IntersectionObserver.prototype.disconnect;
  ResizeObserver.prototype.__check = function () {
    var changes = [];
    for (var i = 0; i < this.__entries.length; i++) {
      var entry = this.__entries[i], box = host('box', entry.target.__id);
      var width = box ? box[6] : 0, height = box ? box[7] : 0;
      var state = width + 'x' + height;
      if (state === entry.state) continue;
      entry.state = state;
      var size = [{ inlineSize: width, blockSize: height }];
      changes.push({
        target: entry.target, contentRect: new DOMRect(0, 0, width, height),
        contentBoxSize: size, borderBoxSize: [{
          inlineSize: box ? box[2] : 0, blockSize: box ? box[3] : 0
        }], devicePixelContentBoxSize: size
      });
    }
    return changes;
  };
  global.ResizeObserver = ResizeObserver;

  // Tell the observers what changed since they were last told.
  function checkViewObservers() {
    var observers = viewObservers.slice();
    for (var i = 0; i < observers.length; i++) {
      try {
        var changes = observers[i].__check();
        if (changes.length) observers[i].__callback.call(observers[i], changes, observers[i]);
      } catch (e) {
        reportError(e);
      }
    }
  }

  function PerformanceObserver() {}
  PerformanceObserver.prototype.observe = PerformanceObserver.prototype.disconnect = function () {};
  PerformanceObserver.prototype.takeRecords = function () { return []; };
  PerformanceObserver.supportedEntryTypes = [];
  global.PerformanceObserver = PerformanceObserver;
  var marks = [];
  var performance = global.performance;
  performance.mark = function (name) {
    var entry = { name: String(name), entryType: 'mark', startTime: clock, duration: 0 };
    marks.push(entry);
    return entry;
  };
  performance.measure = function (name) {
    return { name: String(name), entryType: 'measure', startTime: 0, duration: clock };
  };
  performance.clearMarks = performance.clearMeasures = function () { marks.length = 0; };
  performance.getEntries = function () { return marks.slice(); };
  performance.getEntriesByType = function (type) {
    return marks.filter(function (m) { return m.entryType === type; });
  };
  performance.getEntriesByName = function (name) {
    return marks.filter(function (m) { return m.name === name; });
  };
  performance.timing = { navigationStart: performance.timeOrigin };
  performance.navigation = { type: 0, redirectCount: 0 };

  global.requestIdleCallback = function (callback) {
    return setTimer(function () {
      callback({ didTimeout: false, timeRemaining: function () { return 50; } });
    }, 1, false, []);
  };
  global.cancelIdleCallback = clearTimer;

  // ----- storage -----------------------------------------------------------

  function Storage(local) { hidden(this, '__local', local); }
  Storage.prototype.getItem = function (key) {
    return host('storage', this.__local, 'get', String(key));
  };
  Storage.prototype.setItem = function (key, value) {
    host('storage', this.__local, 'set', String(key), String(value));
  };
  Storage.prototype.removeItem = function (key) {
    host('storage', this.__local, 'remove', String(key));
  };
  Storage.prototype.clear = function () { host('storage', this.__local, 'clear'); };
  Storage.prototype.key = function (index) {
    var keys = host('storage', this.__local, 'keys');
    return index >= 0 && index < keys.length ? keys[index] : null;
  };
  def(Storage.prototype, 'length', function () {
    return host('storage', this.__local, 'keys').length;
  });
  global.Storage = Storage;
  function storageArea(local) {
    var area = new Storage(local);
    if (typeof Proxy !== 'function') return area;
    // `localStorage.name` reads and writes items too.
    return new Proxy(area, {
      get: function (target, key) {
        if (typeof key !== 'string' || key in target) return target[key];
        var value = target.getItem(key);
        return value === null ? undefined : value;
      },
      set: function (target, key, value) {
        target.setItem(key, value);
        return true;
      },
      has: function (target, key) {
        return key in target || (typeof key === 'string' && target.getItem(key) !== null);
      },
      deleteProperty: function (target, key) {
        target.removeItem(key);
        return true;
      },
      ownKeys: function (target) { return host('storage', target.__local, 'keys'); },
      getOwnPropertyDescriptor: function (target, key) {
        var value = typeof key === 'string' ? target.getItem(key) : null;
        return value === null ? undefined
          : { value: value, writable: true, enumerable: true, configurable: true };
      }
    });
  }
  global.localStorage = storageArea(true);
  global.sessionStorage = storageArea(false);
  def(D, 'cookie',
    function () { return host('cookie'); },
    function (value) { host('set_cookie', String(value)); });

  // ----- URL ---------------------------------------------------------------

  function encodeForm(text) {
    return encodeURIComponent(text).replace(/%20/g, '+').replace(/[!'()~]/g, function (c) {
      return '%' + c.charCodeAt(0).toString(16).toUpperCase();
    });
  }
  function decodeForm(text) {
    text = text.replace(/\+/g, ' ');
    try {
      return decodeURIComponent(text);
    } catch (e) {
      return text;
    }
  }
  function URLSearchParams(init) {
    hidden(this, '__list', []);
    hidden(this, '__url', null);
    var i;
    if (init === undefined || init === null) return;
    if (init instanceof URLSearchParams) {
      for (i = 0; i < init.__list.length; i++) this.__list.push(init.__list[i].slice());
    } else if (typeof init === 'object' && typeof init.length === 'number') {
      for (i = 0; i < init.length; i++) this.__list.push([String(init[i][0]), String(init[i][1])]);
    } else if (typeof init === 'object') {
      for (var key in init) this.__list.push([key, String(init[key])]);
    } else {
      var text = String(init).replace(/^\?/, '');
      var pairs = text ? text.split('&') : [];
      for (i = 0; i < pairs.length; i++) {
        if (!pairs[i]) continue;
        var at = pairs[i].indexOf('=');
        this.__list.push(at < 0 ? [decodeForm(pairs[i]), '']
          : [decodeForm(pairs[i].slice(0, at)), decodeForm(pairs[i].slice(at + 1))]);
      }
    }
  }
  var P = URLSearchParams.prototype;
  function paramsChanged(params) {
    if (params.__url) setUrlPart(params.__url, 'search', params.toString(), true);
  }
  P.append = function (name, value) {
    this.__list.push([String(name), String(value)]);
    paramsChanged(this);
  };
  P['delete'] = function (name) {
    name = String(name);
    var kept = this.__list.filter(function (p) { return p[0] !== name; });
    this.__list.length = 0;
    Array.prototype.push.apply(this.__list, kept);
    paramsChanged(this);
  };
  P.get = function (name) {
    name = String(name);
    for (var i = 0; i < this.__list.length; i++) {
      if (this.__list[i][0] === name) return this.__list[i][1];
    }
    return null;
  };
  P.getAll = function (name) {
    name = String(name);
    return this.__list.filter(function (p) { return p[0] === name; })
      .map(function (p) { return p[1]; });
  };
  P.has = function (name) { return this.get(name) !== null; };
  P.set = function (name, value) {
    name = String(name);
    value = String(value);
    var found = false, kept = [];
    for (var i = 0; i < this.__list.length; i++) {
      var pair = this.__list[i];
      if (pair[0] !== name) kept.push(pair);
      else if (!found) {
        found = true;
        kept.push([name, value]);
      }
    }
    if (!found) kept.push([name, value]);
    this.__list.length = 0;
    Array.prototype.push.apply(this.__list, kept);
    paramsChanged(this);
  };
  P.sort = function () {
    this.__list.sort(function (a, b) { return a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0; });
    paramsChanged(this);
  };
  P.forEach = function (callback, self) {
    for (var i = 0; i < this.__list.length; i++) {
      callback.call(self, this.__list[i][1], this.__list[i][0], this);
    }
  };
  P.toString = function () {
    return this.__list.map(function (p) {
      return encodeForm(p[0]) + '=' + encodeForm(p[1]);
    }).join('&');
  };
  def(P, 'size', function () { return this.__list.length; });
  // Lists that can be walked with `for...of`, where the engine has
  // iterators.
  function iterable(proto, entriesOf) {
    proto.entries = function () { return iterate(entriesOf(this)); };
    proto.keys = function () {
      return iterate(entriesOf(this).map(function (e) { return e[0]; }));
    };
    proto.values = function () {
      return iterate(entriesOf(this).map(function (e) { return e[1]; }));
    };
    if (typeof Symbol === 'function' && Symbol.iterator) {
      proto[Symbol.iterator] = proto.entries;
    }
  }
  function iterate(items) {
    var index = 0;
    var iterator = {
      next: function () {
        return index < items.length ? { value: items[index++], done: false }
          : { value: undefined, done: true };
      }
    };
    if (typeof Symbol === 'function' && Symbol.iterator) {
      iterator[Symbol.iterator] = function () { return iterator; };
    }
    return iterator;
  }
  iterable(P, function (params) {
    return params.__list.map(function (p) { return p.slice(); });
  });
  global.URLSearchParams = URLSearchParams;

  var urlParts = ['href', 'protocol', 'username', 'password', 'host', 'hostname', 'port',
    'pathname', 'search', 'hash', 'origin'];
  function URL(url, base) {
    var fields = host('url_parse', String(url),
      base === undefined || base === null ? null : String(base));
    if (!fields) throw new TypeError("Failed to construct 'URL': Invalid URL");
    hidden(this, '__fields', fields);
    hidden(this, '__params', null);
  }
  function setUrlPart(url, part, value, fromParams) {
    var fields = part === 'href' ? host('url_parse', String(value), null)
      : host('url_set', url.__fields[0], part, String(value));
    if (!fields) {
      if (part === 'href') throw new TypeError('Invalid URL');
      return;
    }
    url.__fields = fields;
    if (!fromParams && url.__params) {
      var fresh = new URLSearchParams(fields[8]);
      url.__params.__list.length = 0;
      Array.prototype.push.apply(url.__params.__list, fresh.__list);
    }
  }
  urlParts.forEach(function (part, index) {
    def(URL.prototype, part,
      function () { return this.__fields[index]; },
      part === 'origin' ? undefined : function (value) { setUrlPart(this, part, value); });
  });
  def(URL.prototype, 'searchParams', function () {
    if (!this.__params) {
      this.__params = new URLSearchParams(this.__fields[8]);
      this.__params.__url = this;
    }
    return this.__params;
  });
  URL.prototype.toString = URL.prototype.toJSON = function () { return this.__fields[0]; };
  URL.canParse = function (url, base) {
    return !!host('url_parse', String(url),
      base === undefined || base === null ? null : String(base));
  };
  URL.createObjectURL = function () {
    throw new DOMException('Object URLs are not supported', 'NotSupportedError');
  };
  URL.revokeObjectURL = function () {};
  global.URL = global.webkitURL = URL;

  // Links are URLs too.
  var A = tagPrototypes.a;
  ['protocol', 'username', 'password', 'host', 'hostname', 'port', 'pathname', 'search',
    'hash', 'origin'].forEach(function (part) {
    var index = urlParts.indexOf(part);
    def(A, part,
      function () {
        var fields = host('url_parse', this.href, null);
        return fields ? fields[index] : '';
      },
      function (value) {
        var fields = host('url_set', this.href, part, String(value));
        if (fields) this.href = fields[0];
      });
  });
  A.toString = function () { return this.href; };

  // ----- history -----------------------------------------------------------

  var historyState = null, historyLength = 1;
  var history = {
    scrollRestoration: 'auto',
    pushState: function (state, _, url) {
      if (url !== undefined && url !== null) host('history', String(url));
      historyState = state === undefined ? null : state;
      historyLength++;
    },
    replaceState: function (state, _, url) {
      if (url !== undefined && url !== null) host('history', String(url));
      historyState = state === undefined ? null : state;
    },
    // The session history belongs to the browser; scripts can't walk it.
    back: function () {}, forward: function () {}, go: function () {}
  };
  def(history, 'state', function () { return historyState; });
  def(history, 'length', function () { return historyLength; });
  global.history = history;

  // ----- text, bytes and cloning -------------------------------------------

  // UTF-8 bytes of a string, as an array of numbers.
  function utf8(text) {
    var out = [];
    for (var i = 0; i < text.length; i++) {
      var c = text.charCodeAt(i);
      if (c >= 0xd800 && c < 0xdc00 && i + 1 < text.length) {
        var low = text.charCodeAt(i + 1);
        if (low >= 0xdc00 && low < 0xe000) {
          c = 0x10000 + ((c - 0xd800) << 10) + (low - 0xdc00);
          i++;
        }
      }
      if (c >= 0xd800 && c < 0xe000) c = 0xfffd;
      if (c < 0x80) out.push(c);
      else if (c < 0x800) out.push(0xc0 | (c >> 6), 0x80 | (c & 63));
      else if (c < 0x10000) out.push(0xe0 | (c >> 12), 0x80 | ((c >> 6) & 63), 0x80 | (c & 63));
      else {
        out.push(0xf0 | (c >> 18), 0x80 | ((c >> 12) & 63), 0x80 | ((c >> 6) & 63),
          0x80 | (c & 63));
      }
    }
    return out;
  }
  // The string UTF-8 `bytes` spell, with U+FFFD for what isn't UTF-8.
  function fromUtf8(bytes) {
    var out = [], chunk = '';
    for (var i = 0; i < bytes.length;) {
      var b = bytes[i++], c = 0xfffd, need = 0;
      if (b < 0x80) c = b;
      else if (b >= 0xc2 && b < 0xe0) { need = 1; c = b & 31; }
      else if (b >= 0xe0 && b < 0xf0) { need = 2; c = b & 15; }
      else if (b >= 0xf0 && b < 0xf5) { need = 3; c = b & 7; }
      for (; need > 0; need--) {
        var next = bytes[i];
        if (next === undefined || (next & 0xc0) !== 0x80) {
          c = 0xfffd;
          break;
        }
        c = (c << 6) | (next & 63);
        i++;
      }
      if (c >= 0x10000) {
        c -= 0x10000;
        chunk += String.fromCharCode(0xd800 + (c >> 10), 0xdc00 + (c & 1023));
      } else {
        chunk += String.fromCharCode(c);
      }
      if (chunk.length > 8192) {
        out.push(chunk);
        chunk = '';
      }
    }
    out.push(chunk);
    return out.join('');
  }
  function bytesOf(data) {
    if (typeof ArrayBuffer === 'function') {
      if (data instanceof ArrayBuffer) return new Uint8Array(data);
      if (ArrayBuffer.isView(data)) {
        return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
      }
    }
    return null;
  }
  if (typeof Uint8Array === 'function') {
    global.TextEncoder = function TextEncoder() { this.encoding = 'utf-8'; };
    global.TextEncoder.prototype.encode = function (text) {
      return new Uint8Array(utf8(text === undefined ? '' : String(text)));
    };
    global.TextEncoder.prototype.encodeInto = function (text, target) {
      var bytes = utf8(String(text)), count = Math.min(bytes.length, target.length);
      for (var i = 0; i < count; i++) target[i] = bytes[i];
      return { read: text.length, written: count };
    };
    global.TextDecoder = function TextDecoder(label) {
      var name = label === undefined ? 'utf-8' : String(label).toLowerCase();
      if (name !== 'utf-8' && name !== 'utf8') {
        throw new RangeError("The encoding '" + label + "' is not supported");
      }
      this.encoding = 'utf-8';
    };
    global.TextDecoder.prototype.decode = function (data) {
      if (data === undefined) return '';
      var bytes = bytesOf(data);
      if (!bytes) throw new TypeError('The value is not a buffer');
      return fromUtf8(bytes);
    };
  }

  var base64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  global.btoa = function (text) {
    text = String(text);
    var out = '';
    for (var i = 0; i < text.length; i += 3) {
      var a = text.charCodeAt(i), b = text.charCodeAt(i + 1), c = text.charCodeAt(i + 2);
      if (a > 255 || b > 255 || c > 255) {
        throw new DOMException('The string contains characters outside Latin-1',
          'InvalidCharacterError');
      }
      var n = (a << 16) | ((b || 0) << 8) | (c || 0);
      out += base64.charAt(n >> 18) + base64.charAt((n >> 12) & 63) +
        (i + 1 < text.length ? base64.charAt((n >> 6) & 63) : '=') +
        (i + 2 < text.length ? base64.charAt(n & 63) : '=');
    }
    return out;
  };
  global.atob = function (text) {
    text = String(text).replace(/[\t\n\f\r ]/g, '').replace(/=+$/, '');
    if (text.length % 4 === 1 || /[^A-Za-z0-9+\/]/.test(text)) {
      throw new DOMException('The string is not correctly encoded', 'InvalidCharacterError');
    }
    var out = '', bits = 0, count = 0;
    for (var i = 0; i < text.length; i++) {
      bits = (bits << 6) | base64.indexOf(text.charAt(i));
      count += 6;
      if (count >= 8) {
        count -= 8;
        out += String.fromCharCode((bits >> count) & 255);
      }
    }
    return out;
  };

  global.structuredClone = function (value) {
    var seen = [], copies = [];
    function clone(v) {
      if (v === null || typeof v !== 'object') {
        if (typeof v === 'function' || typeof v === 'symbol') {
          throw new DOMException('The value could not be cloned', 'DataCloneError');
        }
        return v;
      }
      var at = seen.indexOf(v);
      if (at >= 0) return copies[at];
      if (v instanceof Node || v === global) {
        throw new DOMException('The value could not be cloned', 'DataCloneError');
      }
      var copy, i;
      if (v instanceof Date) return new Date(v.getTime());
      if (v instanceof RegExp) return new RegExp(v.source, v.flags);
      var bytes = bytesOf(v);
      if (bytes) {
        return v instanceof ArrayBuffer ? v.slice(0) : new v.constructor(v);
      }
      if (Array.isArray(v)) {
        copy = [];
        seen.push(v);
        copies.push(copy);
        for (i = 0; i < v.length; i++) copy[i] = clone(v[i]);
        return copy;
      }
      if (typeof Map === 'function' && v instanceof Map) {
        copy = new Map();
        seen.push(v);
        copies.push(copy);
        v.forEach(function (item, key) { copy.set(clone(key), clone(item)); });
        return copy;
      }
      if (typeof Set === 'function' && v instanceof Set) {
        copy = new Set();
        seen.push(v);
        copies.push(copy);
        v.forEach(function (item) { copy.add(clone(item)); });
        return copy;
      }
      if (v instanceof Error) {
        copy = new v.constructor(v.message);
        copy.stack = v.stack;
        return copy;
      }
      copy = {};
      seen.push(v);
      copies.push(copy);
      for (var key in v) {
        if (Object.prototype.hasOwnProperty.call(v, key)) copy[key] = clone(v[key]);
      }
      return copy;
    }
    return clone(value);
  };

  if (typeof Uint8Array === 'function') {
    var crypto = {
      getRandomValues: function (array) {
        var bytes = bytesOf(array);
        if (!bytes) throw new TypeError('The value is not an integer array');
        if (bytes.length > 65536) {
          throw new DOMException('Too many bytes requested', 'QuotaExceededError');
        }
        var random = host('random', bytes.length);
        if (!random) throw new DOMException('No source of randomness', 'OperationError');
        for (var i = 0; i < bytes.length; i++) bytes[i] = random[i];
        return array;
      },
      randomUUID: function () {
        var b = crypto.getRandomValues(new Uint8Array(16)), hex = '';
        b[6] = (b[6] & 15) | 64;
        b[8] = (b[8] & 63) | 128;
        for (var i = 0; i < 16; i++) {
          hex += (b[i] < 16 ? '0' : '') + b[i].toString(16);
          if (i === 3 || i === 5 || i === 7 || i === 9) hex += '-';
        }
        return hex;
      }
    };
    global.crypto = crypto;
  }

  // ----- messages ----------------------------------------------------------

  function MessagePort() {
    hidden(this, '__other', null);
    this.onmessage = null;
  }
  inherit(MessagePort, EventTarget);
  MessagePort.prototype.postMessage = function (data) {
    var other = this.__other;
    if (!other) return;
    data = global.structuredClone(data);
    later(function () { dispatch(other, new MessageEvent('message', { data: data })); });
  };
  MessagePort.prototype.start = function () {};
  MessagePort.prototype.close = function () {
    if (this.__other) this.__other.__other = null;
    this.__other = null;
  };
  global.MessagePort = MessagePort;
  global.MessageChannel = function MessageChannel() {
    this.port1 = new MessagePort();
    this.port2 = new MessagePort();
    this.port1.__other = this.port2;
    this.port2.__other = this.port1;
  };
  global.postMessage = function (data) {
    data = global.structuredClone(data);
    later(function () {
      dispatch(global, new MessageEvent('message', {
        data: data, origin: location.origin, source: global
      }));
    });
  };

  // ----- abort -------------------------------------------------------------

  function AbortSignal() {
    this.aborted = false;
    this.reason = undefined;
    this.onabort = null;
  }
  inherit(AbortSignal, EventTarget);
  AbortSignal.prototype.throwIfAborted = function () {
    if (this.aborted) throw this.reason;
  };
  function abortSignal(signal, reason) {
    if (signal.aborted) return;
    signal.aborted = true;
    signal.reason = reason === undefined
      ? new DOMException('The operation was aborted', 'AbortError') : reason;
    fire(signal, 'abort');
  }
  AbortSignal.abort = function (reason) {
    var signal = new AbortSignal();
    abortSignal(signal, reason);
    return signal;
  };
  AbortSignal.timeout = function (ms) {
    var signal = new AbortSignal();
    setTimer(function () {
      abortSignal(signal, new DOMException('The operation timed out', 'TimeoutError'));
    }, ms, false, []);
    return signal;
  };
  function AbortController() { this.signal = new AbortSignal(); }
  AbortController.prototype.abort = function (reason) { abortSignal(this.signal, reason); };
  global.AbortSignal = AbortSignal;
  global.AbortController = AbortController;

  // ----- fetch -------------------------------------------------------------

  // No prototype: a page could hook `Object.prototype` to get at results.
  var waiting = Object.create(null);

  // Start a request; `done` gets `[status, url, headers, text, bytes]`, or
  // a string if it failed.
  function request(method, url, headers, body, mode, credentials, done) {
    var id = host('fetch', method, url, headers, body, mode, credentials);
    waiting[id] = done;
    return id;
  }
  // Fetch a script to run. Its text must never reach the page, which may
  // not be allowed to read it.
  function requestScript(url, done) {
    waiting[host('fetch_script', url)] = done;
  }
  function finished(id) {
    var done = waiting[id];
    delete waiting[id];
    var result = host('fetch_result', id);
    if (!done) return;
    try {
      done(result);
    } catch (e) {
      reportError(e);
    }
  }

  function Headers(init) {
    hidden(this, '__list', []);
    var i;
    if (!init) return;
    if (init instanceof Headers) {
      for (i = 0; i < init.__list.length; i++) this.append(init.__list[i][0], init.__list[i][1]);
    } else if (typeof init.length === 'number') {
      for (i = 0; i < init.length; i++) this.append(init[i][0], init[i][1]);
    } else {
      for (var key in init) this.append(key, init[key]);
    }
  }
  Headers.prototype.append = function (name, value) {
    name = String(name).toLowerCase();
    if (!/^[!#$%&'*+.^_`|~0-9a-z-]+$/.test(name)) {
      throw new TypeError("'" + name + "' is not a valid header name");
    }
    this.__list.push([name, String(value).replace(/^[\t\n\r ]+|[\t\n\r ]+$/g, '')]);
  };
  Headers.prototype['delete'] = function (name) {
    name = String(name).toLowerCase();
    var kept = this.__list.filter(function (h) { return h[0] !== name; });
    this.__list.length = 0;
    Array.prototype.push.apply(this.__list, kept);
  };
  Headers.prototype.get = function (name) {
    name = String(name).toLowerCase();
    var values = this.__list.filter(function (h) { return h[0] === name; })
      .map(function (h) { return h[1]; });
    return values.length ? values.join(', ') : null;
  };
  Headers.prototype.has = function (name) { return this.get(name) !== null; };
  Headers.prototype.set = function (name, value) {
    this['delete'](name);
    this.append(name, value);
  };
  Headers.prototype.forEach = function (callback, self) {
    var entries = headerEntries(this);
    for (var i = 0; i < entries.length; i++) callback.call(self, entries[i][1], entries[i][0], this);
  };
  function headerEntries(headers) {
    var names = [];
    headers.__list.forEach(function (h) { if (names.indexOf(h[0]) < 0) names.push(h[0]); });
    return names.sort().map(function (name) { return [name, headers.get(name)]; });
  }
  iterable(Headers.prototype, headerEntries);
  global.Headers = Headers;
  function flatHeaders(headers) {
    var flat = [];
    headers.__list.forEach(function (h) { flat.push(h[0], h[1]); });
    return flat;
  }

  function Blob(parts, options) {
    var text = '';
    for (var i = 0; parts && i < parts.length; i++) {
      var part = parts[i], bytes = bytesOf(part);
      text += bytes ? fromUtf8(bytes) : part instanceof Blob ? part.__text : String(part);
    }
    hidden(this, '__text', text);
    this.size = utf8(text).length;
    this.type = options && options.type ? String(options.type).toLowerCase() : '';
  }
  Blob.prototype.text = function () { return Promise.resolve(this.__text); };
  Blob.prototype.arrayBuffer = function () {
    return Promise.resolve(new Uint8Array(utf8(this.__text)).buffer);
  };
  Blob.prototype.slice = function (start, end, type) {
    return new Blob([this.__text.slice(start, end)], { type: type });
  };
  global.Blob = Blob;

  function FormData(form) {
    hidden(this, '__list', []);
    if (!(form instanceof Element)) return;
    var controls = form.querySelectorAll('input, select, textarea');
    for (var i = 0; i < controls.length; i++) {
      var control = controls[i], name = control.getAttribute('name');
      var type = (control.getAttribute('type') || '').toLowerCase();
      if (!name || control.disabled) continue;
      if ((type === 'checkbox' || type === 'radio') && !control.checked) continue;
      if (type === 'submit' || type === 'button' || type === 'file' || type === 'image') continue;
      this.__list.push([name, (type === 'checkbox' || type === 'radio') &&
        control.getAttribute('value') === null ? 'on' : control.value]);
    }
  }
  FormData.prototype.append = function (name, value) {
    this.__list.push([String(name), value instanceof Blob ? value.__text : String(value)]);
  };
  FormData.prototype.set = P.set;
  FormData.prototype['delete'] = P['delete'];
  FormData.prototype.get = P.get;
  FormData.prototype.getAll = P.getAll;
  FormData.prototype.has = P.has;
  FormData.prototype.forEach = P.forEach;
  hidden(FormData.prototype, '__url', null);
  iterable(FormData.prototype, function (data) {
    return data.__list.map(function (p) { return p.slice(); });
  });
  global.FormData = FormData;

  // A body as text with its content type. Bodies are sent as UTF-8 text.
  function bodyOf(body) {
    if (body === undefined || body === null) return { text: null, type: null };
    if (typeof body === 'string') return { text: body, type: 'text/plain;charset=UTF-8' };
    if (body instanceof URLSearchParams) {
      return { text: body.toString(), type: 'application/x-www-form-urlencoded;charset=UTF-8' };
    }
    if (body instanceof FormData) {
      var boundary = '----LumaFormBoundary' + String(Math.random()).slice(2), text = '';
      body.__list.forEach(function (pair) {
        text += '--' + boundary + '\r\nContent-Disposition: form-data; name="' +
          pair[0].replace(/"/g, '%22') + '"\r\n\r\n' + pair[1] + '\r\n';
      });
      return { text: text + '--' + boundary + '--\r\n',
        type: 'multipart/form-data; boundary=' + boundary };
    }
    if (body instanceof Blob) return { text: body.__text, type: body.type || null };
    var bytes = bytesOf(body);
    if (bytes) return { text: fromUtf8(bytes), type: null };
    return { text: String(body), type: 'text/plain;charset=UTF-8' };
  }

  // shortcut: no backpressure, byte readers or pipes, until a page needs them
  function ReadableStream(source) {
    var self = this, queue = [], waiting = [], ended = null;
    function settle(resolve, reject) {
      if (queue.length) resolve({ value: queue.shift(), done: false });
      else if (ended.error) reject(ended.reason);
      else resolve({ value: undefined, done: true });
    }
    function flush() {
      while (waiting.length && (queue.length || ended)) settle.apply(null, waiting.shift());
    }
    function end(how) {
      if (ended) return;
      ended = how;
      flush();
      closed.apply(null, how.error ? [null, how.reason] : []);
    }
    var resolveClosed, rejectClosed;
    var whenClosed = new Promise(function (a, b) { resolveClosed = a; rejectClosed = b; });
    whenClosed.catch(function () {});
    function closed(_, reason) { if (ended.error) rejectClosed(reason); else resolveClosed(); }
    var controller = {
      desiredSize: 1,
      enqueue: function (chunk) {
        if (ended) throw new TypeError('The stream is closed');
        queue.push(chunk);
        flush();
      },
      close: function () { end({ error: false }); },
      error: function (reason) { queue = []; end({ error: true, reason: reason }); }
    };
    source = source || {};
    var pulling = false;
    function pull() {
      if (pulling || ended || queue.length || typeof source.pull !== 'function') return;
      pulling = true;
      Promise.resolve(started).then(function () { return source.pull(controller); })
        .then(function () { pulling = false; if (waiting.length) pull(); }, controller.error);
    }
    this.locked = false;
    this.getReader = function () {
      if (self.locked) throw new TypeError('The stream is locked');
      self.locked = true;
      return {
        closed: whenClosed,
        read: function () {
          return new Promise(function (resolve, reject) {
            waiting.push([resolve, reject]);
            flush();
            pull();
          });
        },
        cancel: function (reason) { return cancel(reason); },
        releaseLock: function () { self.locked = false; }
      };
    };
    function cancel(reason) {
      queue = [];
      end({ error: false });
      return Promise.resolve(source.cancel && source.cancel(reason)).then(function () {});
    }
    this.cancel = function (reason) {
      return self.locked ? Promise.reject(new TypeError('The stream is locked')) : cancel(reason);
    };
    var started = typeof source.start === 'function' ? source.start(controller) : undefined;
    Promise.resolve(started).catch(controller.error);
  }
  ReadableStream.prototype.tee = function () {
    var reader = this.getReader(), outs = [], branches = [0, 1].map(function () {
      return new ReadableStream({ start: function (c) { outs.push(c); } });
    });
    (function next() {
      reader.read().then(function (step) {
        outs.forEach(function (c) { if (step.done) c.close(); else c.enqueue(step.value); });
        if (!step.done) next();
      }, function (reason) { outs.forEach(function (c) { c.error(reason); }); });
    })();
    return branches;
  };
  if (typeof Symbol === 'function' && Symbol.asyncIterator) {
    ReadableStream.prototype[Symbol.asyncIterator] = function () {
      var reader = this.getReader();
      return {
        next: reader.read,
        return: function () {
          return reader.cancel().then(function () { return { value: undefined, done: true }; });
        }
      };
    };
  }
  global.ReadableStream = ReadableStream;

  // What requests and responses share: a body read once.
  function bodyMethods(proto) {
    def(proto, 'body', function () {
      var self = this;
      if (!this.__stream) {
        hidden(this, '__stream', new ReadableStream({
          pull: function (controller) {
            return self.arrayBuffer().then(function (buffer) {
              if (buffer.byteLength) controller.enqueue(new Uint8Array(buffer));
              controller.close();
            });
          }
        }));
      }
      return this.__stream;
    });
    function take(self) {
      if (self.bodyUsed) return Promise.reject(new TypeError('The body was already read'));
      self.bodyUsed = true;
      return Promise.resolve(self.__body);
    }
    proto.text = function () {
      return take(this).then(function (body) { return body.text; });
    };
    proto.json = function () {
      return take(this).then(function (body) { return JSON.parse(body.text); });
    };
    proto.arrayBuffer = function () {
      return take(this).then(function (body) {
        if (body.bytes === null) return new Uint8Array(utf8(body.text)).buffer;
        var out = new Uint8Array(body.bytes.length);
        for (var i = 0; i < out.length; i++) out[i] = body.bytes.charCodeAt(i);
        return out.buffer;
      });
    };
    proto.blob = function () {
      var type = this.headers.get('content-type') || '';
      return take(this).then(function (body) { return new Blob([body.text], { type: type }); });
    };
    proto.formData = function () {
      return take(this).then(function (body) {
        var data = new FormData();
        new URLSearchParams(body.text).forEach(function (value, name) {
          data.append(name, value);
        });
        return data;
      });
    };
  }

  var statusTexts = {
    200: 'OK', 201: 'Created', 202: 'Accepted', 204: 'No Content', 206: 'Partial Content',
    301: 'Moved Permanently', 302: 'Found', 304: 'Not Modified', 400: 'Bad Request',
    401: 'Unauthorized', 403: 'Forbidden', 404: 'Not Found', 405: 'Method Not Allowed',
    409: 'Conflict', 410: 'Gone', 429: 'Too Many Requests', 500: 'Internal Server Error',
    502: 'Bad Gateway', 503: 'Service Unavailable', 504: 'Gateway Timeout'
  };
  function Response(body, init) {
    init = init || {};
    var given = bodyOf(body);
    hidden(this, '__body', { text: given.text === null ? '' : given.text, bytes: null });
    this.status = init.status === undefined ? 200 : init.status | 0;
    this.statusText = init.statusText === undefined ? (statusTexts[this.status] || '')
      : String(init.statusText);
    this.ok = this.status >= 200 && this.status < 300;
    this.headers = new Headers(init.headers);
    if (given.type && !this.headers.has('content-type')) {
      this.headers.set('content-type', given.type);
    }
    this.url = '';
    this.redirected = false;
    this.type = 'default';
    this.bodyUsed = false;
  }
  bodyMethods(Response.prototype);
  Response.prototype.clone = function () {
    var copy = new Response(null, {
      status: this.status, statusText: this.statusText, headers: this.headers
    });
    copy.__body = this.__body;
    copy.url = this.url;
    copy.redirected = this.redirected;
    copy.type = this.type;
    return copy;
  };
  Response.error = function () {
    var response = new Response(null, { status: 200 });
    response.status = 0;
    response.ok = false;
    response.type = 'error';
    return response;
  };
  Response.json = function (data, init) {
    var response = new Response(JSON.stringify(data), init);
    response.headers.set('content-type', 'application/json');
    return response;
  };
  Response.redirect = function (url, status) {
    return new Response(null, { status: status || 302, headers: { location: String(url) } });
  };
  global.Response = Response;

  function Request(input, init) {
    init = init || {};
    var from = input instanceof Request ? input : null;
    this.url = host('resolve', from ? from.url : String(input));
    this.method = String(init.method || (from ? from.method : 'GET')).toUpperCase();
    this.headers = new Headers(init.headers || (from ? from.headers : undefined));
    this.mode = init.mode || (from ? from.mode : 'cors');
    if (this.mode !== 'cors' && this.mode !== 'no-cors' && this.mode !== 'same-origin') {
      throw new TypeError("Invalid request mode '" + this.mode + "'");
    }
    this.credentials = init.credentials || (from ? from.credentials : 'same-origin');
    this.cache = init.cache || 'default';
    this.redirect = init.redirect || 'follow';
    this.referrer = 'about:client';
    this.signal = init.signal || (from ? from.signal : new AbortSignal());
    var given = bodyOf(init.body === undefined && from ? from.__body.text : init.body);
    if (given.text !== null && (this.method === 'GET' || this.method === 'HEAD')) {
      throw new TypeError('A GET or HEAD request cannot have a body');
    }
    hidden(this, '__body', { text: given.text, bytes: null });
    if (given.type && !this.headers.has('content-type')) {
      this.headers.set('content-type', given.type);
    }
    this.bodyUsed = false;
  }
  bodyMethods(Request.prototype);
  Request.prototype.clone = function () { return new Request(this); };
  global.Request = Request;

  global.fetch = function (input, init) {
    return new Promise(function (resolve, reject) {
      var wanted = new Request(input, init), settled = false;
      var signal = wanted.signal;
      if (signal.aborted) return reject(signal.reason);
      signal.addEventListener('abort', function () {
        if (!settled) reject(signal.reason);
        settled = true;
      });
      request(wanted.method, wanted.url, flatHeaders(wanted.headers), wanted.__body.text,
        wanted.mode, wanted.credentials, function (result) {
          if (settled) return;
          settled = true;
          if (typeof result === 'string' || !result) {
            host('log', 'warn', 'fetch failed: ' + result);
            return reject(new TypeError('Failed to fetch'));
          }
          var response = new Response(null, { status: 200 });
          response.status = result[0];
          response.ok = result[0] >= 200 && result[0] < 300;
          response.statusText = statusTexts[result[0]] || '';
          response.url = result[1];
          response.redirected = result[1] !== wanted.url && result[1] !== '';
          response.type = result[0] === 0 ? 'opaque'
            : host('url_parse', result[1], null)[10] === location.origin ? 'basic' : 'cors';
          for (var i = 0; i < result[2].length; i += 2) {
            response.headers.append(result[2][i], result[2][i + 1]);
          }
          response.__body = { text: result[3], bytes: result[4] };
          resolve(response);
        });
    });
  };

  function XMLHttpRequest() {
    this.readyState = 0;
    this.status = 0;
    this.statusText = '';
    this.responseText = '';
    this.responseURL = '';
    this.responseType = '';
    this.withCredentials = false;
    this.timeout = 0;
    this.upload = Object.create(EventTarget.prototype);
    hidden(this, '__headers', new Headers());
    hidden(this, '__responseHeaders', new Headers());
    hidden(this, '__request', null);
    hidden(this, '__bytes', null);
    hidden(this, '__run', 0);
  }
  inherit(XMLHttpRequest, EventTarget);
  XMLHttpRequest.UNSENT = XMLHttpRequest.prototype.UNSENT = 0;
  XMLHttpRequest.OPENED = XMLHttpRequest.prototype.OPENED = 1;
  XMLHttpRequest.HEADERS_RECEIVED = XMLHttpRequest.prototype.HEADERS_RECEIVED = 2;
  XMLHttpRequest.LOADING = XMLHttpRequest.prototype.LOADING = 3;
  XMLHttpRequest.DONE = XMLHttpRequest.prototype.DONE = 4;
  var X = XMLHttpRequest.prototype;
  function xhrState(xhr, state) {
    xhr.readyState = state;
    fire(xhr, 'readystatechange');
  }
  X.open = function (method, url, async) {
    this.__request = {
      method: String(method).toUpperCase(), url: host('resolve', String(url)),
      async: async === undefined ? true : !!async
    };
    this.__headers = new Headers();
    this.__run++;
    this.status = 0;
    this.responseText = '';
    xhrState(this, 1);
  };
  X.setRequestHeader = function (name, value) {
    if (this.readyState !== 1) throw new DOMException('The request is not open', 'InvalidStateError');
    this.__headers.append(name, value);
  };
  X.overrideMimeType = function () {};
  X.send = function (body) {
    if (this.readyState !== 1 || !this.__request) {
      throw new DOMException('The request is not open', 'InvalidStateError');
    }
    var xhr = this, wanted = this.__request, run = this.__run;
    var given = bodyOf(wanted.method === 'GET' || wanted.method === 'HEAD' ? null : body);
    if (given.type && !this.__headers.has('content-type')) {
      this.__headers.set('content-type', given.type);
    }
    var credentials = this.withCredentials ? 'include' : 'same-origin';
    function done(result) {
      if (xhr.__run !== run) return;
      if (typeof result === 'string' || !result) {
        host('log', 'warn', 'XMLHttpRequest failed: ' + result);
        xhr.status = 0;
        xhrState(xhr, 4);
        fire(xhr, 'error');
        fire(xhr, 'loadend');
        return;
      }
      xhr.status = result[0];
      xhr.statusText = statusTexts[result[0]] || '';
      xhr.responseURL = result[1];
      xhr.__responseHeaders = new Headers();
      for (var i = 0; i < result[2].length; i += 2) {
        xhr.__responseHeaders.append(result[2][i], result[2][i + 1]);
      }
      xhrState(xhr, 2);
      xhr.responseText = result[3];
      xhr.__bytes = result[4];
      xhrState(xhr, 3);
      xhrState(xhr, 4);
      fire(xhr, 'load');
      fire(xhr, 'loadend');
    }
    fire(this, 'loadstart');
    if (wanted.async) {
      request(wanted.method, wanted.url, flatHeaders(this.__headers), given.text, 'cors',
        credentials, done);
    } else {
      done(host('fetch_sync', wanted.method, wanted.url, flatHeaders(this.__headers),
        given.text, 'cors', credentials));
    }
  };
  X.abort = function () {
    this.__run++;
    if (this.readyState > 0 && this.readyState < 4) {
      this.status = 0;
      xhrState(this, 4);
      fire(this, 'abort');
      fire(this, 'loadend');
    }
    this.readyState = 0;
  };
  X.getResponseHeader = function (name) { return this.__responseHeaders.get(name); };
  X.getAllResponseHeaders = function () {
    return headerEntries(this.__responseHeaders).map(function (h) {
      return h[0] + ': ' + h[1] + '\r\n';
    }).join('');
  };
  def(X, 'response', function () {
    if (this.readyState !== 4) return this.responseType === '' ? this.responseText : null;
    switch (this.responseType) {
      case '': case 'text': return this.responseText;
      case 'json':
        try {
          return JSON.parse(this.responseText);
        } catch (e) {
          return null;
        }
      case 'arraybuffer':
        if (this.__bytes === null) return new Uint8Array(utf8(this.responseText)).buffer;
        var out = new Uint8Array(this.__bytes.length);
        for (var i = 0; i < out.length; i++) out[i] = this.__bytes.charCodeAt(i);
        return out.buffer;
      case 'blob': return new Blob([this.responseText]);
      default: return null;
    }
  });
  def(X, 'responseXML', function () { return null; });
  global.XMLHttpRequest = XMLHttpRequest;

  // Beacons report on the user; they are accepted and not sent.
  global.navigator.sendBeacon = function () { return true; };

  // ----- scripts and resources added by script -----------------------------

  def(tagPrototypes.script, 'text',
    function () { return host('text', this.__id); },
    function (value) { host('set_text', this.__id, String(value)); });
  var currentScript = null;
  def(D, 'currentScript', function () {
    return currentScript || wrap(host('current_script'));
  });

  function isClassicType(type) {
    type = (type || '').replace(/;.*/, '').replace(/^\s+|\s+$/g, '').toLowerCase();
    return type === '' || /^(text|application)\/(x-)?(java|ecma)script$/.test(type);
  }
  // Run source text as a classic script of the page.
  function runSource(element, source, name) {
    var previous = currentScript;
    currentScript = element;
    try {
      evaluate(source + '\n//# sourceURL=' + String(name).replace(/\s/g, '%20'));
    } catch (e) {
      reportError(e);
    }
    currentScript = previous;
  }
  // A `<script>` element was inserted into the document by script.
  function runInserted(element) {
    var type = host('attr', element.__id, 'type');
    var isModule = type !== null && type.replace(/\s/g, '').toLowerCase() === 'module';
    if (!isModule && !isClassicType(type)) return;
    var src = host('attr', element.__id, 'src');
    if (src === null && !host('text', element.__id)) return;
    // A script runs once, however often it is moved.
    if (host('script_started', element.__id)) return;
    if (src === null) {
      if (isModule) return; // Inline modules can only come from the parser.
      runSource(element, host('text', element.__id), location.href + ' (inserted script)');
      return;
    }
    var url = host('resolve', src);
    if (isModule) {
      // Dynamic import loads, links and runs the module graph.
      try {
        evaluate('import(' + JSON.stringify(url) + ')').then(
          function () { fire(element, 'load'); },
          function (e) {
            reportError(e);
            fire(element, 'error');
          });
      } catch (e) {
        reportError(e);
      }
      return;
    }
    try {
      requestScript(url, function (result) {
        if (typeof result === 'string' || !result || result[0] < 200 || result[0] >= 300) {
          host('log', 'warn', 'script not loaded: ' +
            (typeof result === 'string' ? result : url + ': HTTP ' + (result && result[0])));
          fire(element, 'error');
          return;
        }
        runSource(element, result[3], result[1]);
        fire(element, 'load');
      });
    } catch (e) {
      reportError(e);
      later(function () { fire(element, 'error'); });
    }
  }
  // An image or stylesheet link got a source. The page fetches what the
  // document needs after scripts run; scripts waiting on `load` are told
  // right away.
  function resourceChanged(id) {
    var name = rawHost('name', id);
    if (name !== 'img' && name !== 'link') return;
    var element = wrap(id);
    var source = rawHost('attr', id, name === 'img' ? 'src' : 'href');
    // One `load` per source, however the element is moved about.
    if (source === null || element.__loaded === source) return;
    hidden(element, '__loaded', source);
    later(function () { fire(element, 'load'); });
  }
  global.Image = function Image(width, height) {
    var image = wrap(host('create_element', 'img'));
    if (width !== undefined) image.width = width;
    if (height !== undefined) image.height = height;
    return image;
  };
  global.Image.prototype = tagPrototypes.img;
  def(tagPrototypes.img, 'complete', function () { return true; });
  def(tagPrototypes.img, 'naturalWidth', function () { return this.width; });
  def(tagPrototypes.img, 'naturalHeight', function () { return this.height; });
  def(tagPrototypes.img, 'currentSrc', function () { return this.src; });
  tagPrototypes.img.decode = function () { return Promise.resolve(); };
  global.Option = function Option(text, value) {
    var option = wrap(host('create_element', 'option'));
    if (text !== undefined) option.textContent = text;
    if (value !== undefined) option.value = value;
    return option;
  };
  global.Option.prototype = tagPrototypes.option;

  // `<template>`: its children are its content.
  def(tagPrototypes.template, 'content', function () {
    if (!this.__content) {
      var content = Object.create(DocumentFragment.prototype);
      Object.defineProperty(content, '__id', { value: this.__id });
      Object.defineProperty(content, 'nodeType', { value: 11 });
      Object.defineProperty(content, 'nodeName', { value: '#document-fragment' });
      content.cloneNode = function (deep) {
        var fragment = wrap(host('create_fragment'));
        if (!deep) return fragment;
        var copy = host('clone', this.__id, true), ids = rawHost('children', copy);
        for (var i = 0; i < ids.length; i++) rawHost('insert', fragment.__id, ids[i], null);
        return fragment;
      };
      hidden(this, '__content', content);
    }
    return this.__content;
  });

  // Controls know their form.
  ['button', 'fieldset', 'input', 'label', 'legend', 'option', 'output', 'select', 'textarea']
    .forEach(function (tag) {
      def(tagPrototypes[tag], 'form', function () { return this.closest('form'); });
    });
  def(tagPrototypes.form, 'elements', function () {
    return this.querySelectorAll('input, select, textarea, button');
  });
  def(tagPrototypes.form, 'length', function () { return this.elements.length; });
  tagPrototypes.form.checkValidity = tagPrototypes.form.reportValidity = function () {
    return true;
  };
  def(tagPrototypes.select, 'options', function () { return this.querySelectorAll('option'); });
  def(tagPrototypes.select, 'selectedIndex', function () {
    var options = this.options;
    for (var i = 0; i < options.length; i++) if (options[i].selected) return i;
    return options.length ? 0 : -1;
  }, function (index) {
    var options = this.options;
    for (var i = 0; i < options.length; i++) options[i].selected = i === index;
  });
  tagPrototypes.select.add = function (option, before) {
    if (typeof before === 'number') before = this.options[before];
    if (before) before.parentNode.insertBefore(option, before);
    else this.appendChild(option);
  };
  tagPrototypes.select.remove = function (index) {
    var element = arguments.length ? this.options[index] : this;
    if (element && element.parentNode) element.parentNode.removeChild(element);
  };
  def(tagPrototypes.option, 'text',
    function () { return this.textContent; },
    function (value) { this.textContent = value; });
  ['input', 'textarea'].forEach(function (tag) {
    var proto = tagPrototypes[tag];
    proto.select = proto.setSelectionRange = function () {};
    proto.checkValidity = proto.reportValidity = function () { return true; };
    def(proto, 'defaultValue',
      function () { return this.value; },
      function (value) { this.value = value; });
  });

  // ----- focus -------------------------------------------------------------

  var active = null;
  def(D, 'activeElement', function () {
    return active && active.isConnected ? active : this.body;
  });
  H.focus = function () {
    if (active === this) return;
    var previous = active;
    active = this;
    if (previous) {
      dispatch(previous, new global.FocusEvent('blur', { relatedTarget: this }));
      dispatch(previous, new global.FocusEvent('focusout', { bubbles: true, relatedTarget: this }));
    }
    dispatch(this, new global.FocusEvent('focus', { relatedTarget: previous }));
    dispatch(this, new global.FocusEvent('focusin', { bubbles: true, relatedTarget: previous }));
  };
  H.blur = function () {
    if (active !== this) return;
    active = null;
    dispatch(this, new global.FocusEvent('blur'));
    dispatch(this, new global.FocusEvent('focusout', { bubbles: true }));
  };

  // ----- walking the tree --------------------------------------------------

  var NodeFilter = {
    FILTER_ACCEPT: 1, FILTER_REJECT: 2, FILTER_SKIP: 3, SHOW_ALL: 0xffffffff,
    SHOW_ELEMENT: 1, SHOW_TEXT: 4, SHOW_COMMENT: 128, SHOW_DOCUMENT: 256,
    SHOW_DOCUMENT_FRAGMENT: 1024
  };
  global.NodeFilter = NodeFilter;
  function TreeWalker(root, show, filter) {
    this.root = asNode(root);
    this.whatToShow = show === undefined || show === null ? 0xffffffff : show >>> 0;
    this.filter = filter || null;
    this.currentNode = root;
  }
  TreeWalker.prototype.__accept = function (node) {
    if (!((this.whatToShow >>> (node.nodeType - 1)) & 1)) return 3;
    var filter = this.filter;
    if (!filter) return 1;
    return typeof filter === 'function' ? filter(node) : filter.acceptNode(node);
  };
  // The next node in document order within the root, skipping rejected
  // subtrees.
  TreeWalker.prototype.nextNode = function () {
    var id = this.currentNode.__id, root = this.root.__id, descend = true;
    for (;;) {
      var next = descend ? rawHost('first', id) : null;
      while (next === null) {
        if (id === root) return null;
        next = rawHost('next', id);
        if (next === null) {
          id = rawHost('parent', id);
          if (id === null) return null;
        }
      }
      id = next;
      var node = wrap(id), verdict = this.__accept(node);
      if (verdict === 1) {
        this.currentNode = node;
        return node;
      }
      descend = verdict !== 2;
    }
  };
  TreeWalker.prototype.parentNode = function () {
    var id = this.currentNode.__id;
    while (id !== this.root.__id) {
      id = rawHost('parent', id);
      if (id === null) return null;
      var node = wrap(id);
      if (this.__accept(node) === 1) {
        this.currentNode = node;
        return node;
      }
    }
    return null;
  };
  TreeWalker.prototype.firstChild = function () {
    for (var id = rawHost('first', this.currentNode.__id); id !== null; id = rawHost('next', id)) {
      if (this.__accept(wrap(id)) === 1) return (this.currentNode = wrap(id));
    }
    return null;
  };
  TreeWalker.prototype.nextSibling = function () {
    for (var id = rawHost('next', this.currentNode.__id); id !== null; id = rawHost('next', id)) {
      if (this.__accept(wrap(id)) === 1) return (this.currentNode = wrap(id));
    }
    return null;
  };
  D.createTreeWalker = function (root, show, filter) {
    return new TreeWalker(root, show, filter);
  };
  D.createNodeIterator = function (root, show, filter) {
    var walker = new TreeWalker(root, show, filter), first = true;
    return {
      root: root,
      nextNode: function () {
        if (first) {
          first = false;
          if (walker.__accept(root) === 1) return root;
        }
        return walker.nextNode();
      },
      detach: function () {}
    };
  };
  D.createRange = function () {
    var context = null;
    return {
      collapsed: true,
      setStart: function (node) { context = node; }, setEnd: function () {},
      setStartBefore: function (node) { context = node.parentNode; },
      setStartAfter: function (node) { context = node.parentNode; },
      setEndBefore: function () {}, setEndAfter: function () {},
      selectNode: function (node) { context = node.parentNode; },
      selectNodeContents: function (node) { context = node; },
      collapse: function () {}, detach: function () {},
      createContextualFragment: function (html) {
        var name = context instanceof Element ? context.localName : 'div';
        var holder = host('create_element', name), fragment = wrap(host('create_fragment'));
        rawHost('set_html', holder, String(html));
        var ids = rawHost('children', holder);
        for (var i = 0; i < ids.length; i++) rawHost('insert', fragment.__id, ids[i], null);
        return fragment;
      },
      getBoundingClientRect: function () {
        return context instanceof Element ? context.getBoundingClientRect()
          : new DOMRect(0, 0, 0, 0);
      },
      getClientRects: function () { return []; }
    };
  };
  N.compareDocumentPosition = function (other) {
    if (other === this) return 0;
    function path(node) {
      var ids = [];
      for (var id = node.__id; id !== null; id = rawHost('parent', id)) ids.unshift(id);
      return ids;
    }
    var mine = path(this), theirs = path(asNode(other));
    if (mine[0] !== theirs[0]) return 1 | 32 | 2;
    var i = 0;
    while (i < mine.length && i < theirs.length && mine[i] === theirs[i]) i++;
    if (i === mine.length) return 16 | 4;   // `other` is inside this node.
    if (i === theirs.length) return 8 | 2;  // `other` contains this node.
    var siblings = rawHost('children', mine[i - 1]);
    return siblings.indexOf(mine[i]) < siblings.indexOf(theirs[i]) ? 4 : 2;
  };
  N.normalize = function () {};
  N.isEqualNode = function (other) {
    return other instanceof Node && this.nodeType === other.nodeType &&
      (this.nodeType === 1 ? this.outerHTML === other.outerHTML
        : this.textContent === other.textContent);
  };

  // ----- the rest of the document and window -------------------------------

  def(D, 'hidden', function () { return false; });
  def(D, 'visibilityState', function () { return 'visible'; });
  D.hasFocus = function () { return true; };
  def(D, 'referrer', function () { return ''; });
  def(D, 'domain', function () { return location.hostname; });
  def(D, 'characterSet', function () { return 'UTF-8'; });
  def(D, 'charset', function () { return 'UTF-8'; });
  def(D, 'compatMode', function () { return 'CSS1Compat'; });
  def(D, 'contentType', function () { return 'text/html'; });
  def(D, 'scrollingElement', function () { return this.documentElement; });
  def(D, 'fonts', function () {
    return {
      ready: Promise.resolve(), status: 'loaded',
      load: function () { return Promise.resolve([]); },
      check: function () { return true; },
      addEventListener: function () {}, removeEventListener: function () {}
    };
  });
  D.elementFromPoint = function (x, y) {
    if (!(isFinite(x) && isFinite(y)) || x < 0 || y < 0) return null;
    var size = host('viewport');
    if (x >= size[0] || y >= size[1]) return null;
    return wrap(host('element_at', +x, +y));
  };
  D.elementsFromPoint = function (x, y) {
    var out = [];
    for (var el = this.elementFromPoint(x, y); el; el = el.parentElement) out.push(el);
    return out;
  };
  D.caretRangeFromPoint = D.caretPositionFromPoint = function () { return null; };
  D.getElementsByName = function (name) {
    return this.querySelectorAll('[name="' + String(name).replace(/["\\]/g, '\\$&') + '"]');
  };
  D.getSelection = global.getSelection = function () {
    return {
      rangeCount: 0, isCollapsed: true, anchorNode: null, focusNode: null, type: 'None',
      removeAllRanges: function () {}, addRange: function () {}, collapse: function () {},
      toString: function () { return ''; }
    };
  };
  D.importNode = function (node, deep) {
    var copy = asNode(node).cloneNode(deep);
    global.customElements.upgrade(copy);
    return copy;
  };
  D.adoptNode = function (node) { return asNode(node); };

  var navigator = global.navigator;
  navigator.userAgent = host('user_agent');
  navigator.appVersion = navigator.userAgent.replace(/^Mozilla\//, '');
  navigator.platform = 'MacIntel';
  navigator.vendor = 'Google Inc.';
  navigator.product = 'Gecko';
  navigator.hardwareConcurrency = 4;
  navigator.maxTouchPoints = 0;
  navigator.doNotTrack = '1';
  navigator.cookieEnabled = /^https?:$/.test(location.protocol);
  navigator.javaEnabled = function () { return false; };

  global.CSS = {
    supports: function (property, value) {
      return host('supports', value === undefined ? String(property)
        : '(' + property + ': ' + value + ')');
    },
    escape: function (text) {
      return String(text).replace(/[^a-zA-Z0-9_\u00a0-\uffff-]/g, function (c) {
        return '\\' + c;
      }).replace(/^(-?)(\d)/, function (_, dash, digit) {
        return dash + '\\3' + digit + ' ';
      });
    }
  };
  global.confirm = function (message) {
    host('log', 'log', 'confirm: ' + message + ' (answered no)');
    return false;
  };
  global.prompt = function (message) {
    host('log', 'log', 'prompt: ' + message + ' (cancelled)');
    return null;
  };
  global.open = function () { return null; };
  global.close = global.print = global.stop = global.focus = global.blur = function () {};
  global.frames = global;
  global.length = 0;
  global.frameElement = null;
  global.opener = null;
  global.closed = false;
  global.name = '';
  global.isSecureContext = location.protocol === 'https:';
  global.origin = location.origin;
  global.locationbar = global.menubar = global.toolbar = { visible: true };

  var createElement = D.createElement;
  D.createElement = function (name) {
    var element = createElement.call(this, name);
    if (customNames.length && isRegistered(element.localName)) upgrade(element.__id);
    return element;
  };

  // ----- shadow trees ------------------------------------------------------

  // Shadow DOM is emulated (see `SHADOW_ROOT` in `host.rs`): a shadow
  // root's content is kept before its host's children, and layout shows a
  // host's flat tree.
  function ShadowRoot() { throw new TypeError('Illegal constructor'); }
  inherit(ShadowRoot, DocumentFragment);
  var SR = ShadowRoot.prototype;
  def(SR, 'host', function () { return wrap(rawHost('shadow_host', this.__id)); });
  def(SR, 'mode', function () { return 'open'; });
  def(SR, 'innerHTML',
    function () { return host('html', this.__id, false); },
    function (value) {
      host('set_html', this.__id, value === null || value === undefined ? '' : String(value));
    });
  def(SR, 'activeElement', function () { return null; });
  def(SR, 'delegatesFocus', function () { return false; });
  def(SR, 'styleSheets', function () { return []; });
  shadowPrototype = SR;
  global.ShadowRoot = ShadowRoot;
  E.attachShadow = function (init) {
    var root = wrap(host('attach_shadow', this.__id));
    hidden(root, '__closed', !!init && init.mode === 'closed');
    return root;
  };
  def(E, 'shadowRoot', function () {
    var root = wrap(rawHost('shadow_root', this.__id));
    return root && !root.__closed ? root : null;
  });
  def(E, 'assignedSlot', function () { return null; });
  def(E, 'slot',
    function () { return this.getAttribute('slot') || ''; },
    function (value) { this.setAttribute('slot', value); });
  tagPrototypes.slot.assignedNodes = tagPrototypes.slot.assignedElements = function () {
    return [];
  };
  // Being in a shadow tree of a connected host is being connected.
  connected = function (id) {
    for (;;) {
      var parent = rawHost('parent', id);
      if (parent === null) {
        var kind = rawHost('kind', id);
        if (kind === 9) return true;
        parent = kind === 11 ? rawHost('shadow_host', id) : null;
        if (parent === null) return false;
      }
      id = parent;
    }
  };
  def(N, 'isConnected', function () { return connected(this.__id); });
  // Events cross from a shadow tree into its host's.
  parentInPath = function (id) {
    var parent = rawHost('parent', id);
    return parent === null && rawHost('kind', id) === 11 ? rawHost('shadow_host', id) : parent;
  };
  within = function (id, selector) {
    if (rawHost('kind', id) !== 1) return [];
    var found = rawHost('query', id, selector, true, true);
    if (rawHost('matches', id, selector)) found.unshift(id);
    return found;
  };

  // Constructed stylesheets: adopting one adds a `<style>` with its text.
  function CSSStyleSheet() {
    hidden(this, '__text', '');
    hidden(this, '__styles', []);
    this.cssRules = [];
    this.disabled = false;
  }
  function sheetChanged(sheet) {
    for (var i = 0; i < sheet.__styles.length; i++) {
      rawHost('set_text', sheet.__styles[i], sheet.__text);
    }
  }
  CSSStyleSheet.prototype.replaceSync = function (text) {
    this.__text = String(text);
    this.cssRules = [];
    sheetChanged(this);
  };
  CSSStyleSheet.prototype.replace = function (text) {
    this.replaceSync(text);
    return Promise.resolve(this);
  };
  CSSStyleSheet.prototype.insertRule = function (rule, index) {
    index = index === undefined ? 0 : index | 0;
    this.cssRules.splice(index, 0, { cssText: String(rule) });
    this.__text = this.cssRules.map(function (r) { return r.cssText; }).join('\n');
    sheetChanged(this);
    return index;
  };
  CSSStyleSheet.prototype.deleteRule = function (index) {
    this.cssRules.splice(index, 1);
    this.__text = this.cssRules.map(function (r) { return r.cssText; }).join('\n');
    sheetChanged(this);
  };
  global.CSSStyleSheet = global.StyleSheet = CSSStyleSheet;
  function adoptable(proto, containerOf) {
    def(proto, 'adoptedStyleSheets',
      function () { return this.__adopted || []; },
      function (sheets) {
        var old = this.__adopted || [], i;
        for (i = 0; i < old.length; i++) {
          var styles = old[i].__styles, mine = (this.__adoptedStyles || {})[i];
          if (mine !== undefined) {
            rawHost('remove', mine);
            styles.splice(styles.indexOf(mine), 1);
          }
        }
        var made = {}, container = containerOf(this);
        sheets = Array.prototype.slice.call(sheets || []);
        for (i = 0; container !== null && i < sheets.length; i++) {
          if (!(sheets[i] instanceof CSSStyleSheet)) continue;
          var style = rawHost('create_element', 'style');
          rawHost('set_text', style, sheets[i].__text);
          rawHost('insert', container, style, null);
          sheets[i].__styles.push(style);
          made[i] = style;
        }
        hidden(this, '__adopted', sheets);
        hidden(this, '__adoptedStyles', made);
      });
  }
  adoptable(SR, function (root) { return root.__id; });
  adoptable(D, function (doc) {
    var head = doc.head;
    return head ? head.__id : null;
  });
  def(D, 'styleSheets', function () { return []; });

  // ----- collections -------------------------------------------------------

  iterable(L, function (list) {
    return tokens(list).map(function (token, index) { return [index, token]; });
  });
  if (typeof Symbol === 'function' && Symbol.iterator) L[Symbol.iterator] = L.values;

  // Lists of nodes are arrays (snapshots) that answer to the DOM's names.
  function NodeList() { throw new TypeError('Illegal constructor'); }
  NodeList.prototype = Object.create(Array.prototype);
  hidden(NodeList.prototype, 'constructor', NodeList);
  hidden(NodeList.prototype, 'item', function (index) {
    return index >= 0 && index < this.length ? this[index] : null;
  });
  hidden(NodeList.prototype, 'namedItem', function (name) {
    for (var i = 0; i < this.length; i++) {
      var node = this[i];
      if (node.nodeType === 1 &&
          (node.id === name || node.getAttribute('name') === name)) return node;
    }
    return null;
  });
  global.NodeList = global.HTMLCollection = NodeList;
  listOf = function (nodes) {
    Object.setPrototypeOf(nodes, NodeList.prototype);
    return nodes;
  };

  // ----- other documents ---------------------------------------------------

  function DocumentType() { throw new TypeError('Illegal constructor'); }
  inherit(DocumentType, Node);
  def(DocumentType.prototype, 'name', function () { return host('name', this.__id); });
  def(DocumentType.prototype, 'publicId', function () { return ''; });
  def(DocumentType.prototype, 'systemId', function () { return ''; });
  childMethods(DocumentType.prototype);
  doctypePrototype = DocumentType.prototype;
  global.DocumentType = DocumentType;
  def(D, 'doctype', function () {
    var ids = host('children', this.__id);
    for (var i = 0; i < ids.length; i++) if (host('kind', ids[i]) === 10) return wrap(ids[i]);
    return null;
  });

  // A document that isn't the page's: a detached tree that answers like
  // a document. `html` is parsed into it.
  function otherDocument(html) {
    var holder = host('create_element', 'html');
    var doc = Object.create(Document.prototype);
    Object.defineProperty(doc, '__id', { value: holder });
    Object.defineProperty(doc, 'nodeType', { value: 9 });
    Object.defineProperty(doc, 'nodeName', { value: '#document' });
    Object.defineProperty(doc, 'documentElement', { get: function () { return wrap(holder); } });
    Object.defineProperty(doc, 'defaultView', { value: null });
    Object.defineProperty(doc, 'readyState', { value: 'complete' });
    var hasParts = /<(head|body)[\s>]/i.test(html);
    if (hasParts) {
      // `innerHTML` on an `<html>` holder keeps head and body content
      // apart only if they are spelled out.
      var head = host('create_element', 'head'), body = host('create_element', 'body');
      rawHost('insert', holder, head, null);
      rawHost('insert', holder, body, null);
      var headHtml = /<head[^>]*>([\s\S]*?)<\/head>/i.exec(html);
      var bodyHtml = /<body[^>]*>([\s\S]*?)(<\/body>|$)/i.exec(html);
      rawHost('set_html', head, headHtml ? headHtml[1] : '');
      rawHost('set_html', body, bodyHtml ? bodyHtml[1] : '');
    } else {
      var only = host('create_element', 'body');
      rawHost('insert', holder, host('create_element', 'head'), null);
      rawHost('insert', holder, only, null);
      rawHost('set_html', only, html);
    }
    return doc;
  }
  def(D, 'implementation', function () {
    return {
      createHTMLDocument: function (title) {
        var doc = otherDocument('');
        if (title !== undefined) doc.title = title;
        return doc;
      },
      createDocument: function () { return otherDocument(''); },
      hasFeature: function () { return true; }
    };
  });
  global.DOMParser = function DOMParser() {};
  global.DOMParser.prototype.parseFromString = function (text) {
    return otherDocument(String(text));
  };
  global.XMLSerializer = function XMLSerializer() {};
  global.XMLSerializer.prototype.serializeToString = function (node) {
    return asNode(node).nodeType === 1 ? node.outerHTML
      : node.nodeType === 3 ? node.data : host('html', node.__id, false);
  };

  // ----- media, canvas and other element kinds -----------------------------

  function HTMLMediaElement() { throw new TypeError('Illegal constructor'); }
  inherit(HTMLMediaElement, HTMLElement);
  var M = HTMLMediaElement.prototype;
  // Audio and video are not played.
  M.play = function () {
    return Promise.reject(new DOMException('Media playback is not supported',
      'NotSupportedError'));
  };
  M.pause = M.load = function () {};
  M.canPlayType = function () { return ''; };
  def(M, 'paused', function () { return true; });
  def(M, 'ended', function () { return false; });
  def(M, 'readyState', function () { return 0; });
  def(M, 'duration', function () { return NaN; });
  M.currentTime = 0;
  M.volume = 1;
  ['muted', 'autoplay', 'loop', 'controls'].forEach(function (name) {
    reflectBoolean(M, name, name);
  });
  global.HTMLMediaElement = HTMLMediaElement;
  ['audio', 'video'].forEach(function (tag) {
    Object.setPrototypeOf(tagPrototypes[tag], M);
    Object.setPrototypeOf(tagPrototypes[tag].constructor, HTMLMediaElement);
  });
  // No drawing contexts: `getContext` reports each kind as unsupported.
  tagPrototypes.canvas.getContext = function () { return null; };
  tagPrototypes.canvas.toDataURL = function () { return 'data:,'; };
  tagPrototypes.dialog.show = tagPrototypes.dialog.showModal = function () {
    this.setAttribute('open', '');
  };
  tagPrototypes.dialog.close = function () {
    this.removeAttribute('open');
    fire(this, 'close');
  };
  // shortcut: no light dismiss or `toggle` events, until a page relies on them
  H.showPopover = function () { this.setAttribute('luma-popover-open', ''); };
  H.hidePopover = function () { this.removeAttribute('luma-popover-open'); };
  H.togglePopover = function () { return this.toggleAttribute('luma-popover-open'); };
  // A `<style>` element's sheet, enough for libraries that add rules one
  // at a time: its rules are the element's text.
  def(tagPrototypes.style, 'sheet', function () {
    if (!this.__sheet) {
      var sheet = new CSSStyleSheet(), text = host('text', this.__id);
      if (text) sheet.cssRules.push({ cssText: text });
      sheet.__styles.push(this.__id);
      sheet.ownerNode = this;
      hidden(this, '__sheet', sheet);
    }
    return this.__sheet;
  });
  def(tagPrototypes.link, 'sheet', function () { return null; });
  def(tagPrototypes.link, 'relList', function () {
    var link = this;
    return {
      supports: function (token) { return /^(stylesheet|icon)$/i.test(token); },
      contains: function (token) {
        return (link.rel || '').toLowerCase().split(/\s+/).indexOf(String(token).toLowerCase()) >= 0;
      }
    };
  });
  // Frames aren't loaded: each is an empty document scripts can fill.
  def(tagPrototypes.iframe, 'contentWindow', function () {
    if (!this.isConnected) return null;
    if (!this.__window) {
      var doc = otherDocument('');
      doc.open = doc.close = function () {};
      doc.write = doc.writeln = function (html) { doc.body.innerHTML += html; };
      var win = {
        document: doc, parent: global, top: global, frameElement: this,
        location: { href: this.src || 'about:blank' }, getComputedStyle: global.getComputedStyle,
        postMessage: function () {}, focus: function () {},
        addEventListener: function () {}, removeEventListener: function () {}
      };
      win.window = win.self = win;
      hidden(this, '__window', win);
    }
    return this.__window;
  });
  def(tagPrototypes.iframe, 'contentDocument', function () {
    var win = this.contentWindow, src = this.src;
    var foreign = /^https?:/.test(src) && src.indexOf(location.origin + '/') !== 0;
    return win && !foreign ? win.document : null;
  });

  function MediaError() { throw new TypeError('Illegal constructor'); }
  MediaError.MEDIA_ERR_ABORTED = 1;
  MediaError.MEDIA_ERR_NETWORK = 2;
  MediaError.MEDIA_ERR_DECODE = 3;
  MediaError.MEDIA_ERR_SRC_NOT_SUPPORTED = 4;
  global.MediaError = MediaError;
  HTMLMediaElement.HAVE_NOTHING = M.HAVE_NOTHING = 0;
  HTMLMediaElement.HAVE_METADATA = M.HAVE_METADATA = 1;
  HTMLMediaElement.HAVE_CURRENT_DATA = M.HAVE_CURRENT_DATA = 2;
  HTMLMediaElement.HAVE_FUTURE_DATA = M.HAVE_FUTURE_DATA = 3;
  HTMLMediaElement.HAVE_ENOUGH_DATA = M.HAVE_ENOUGH_DATA = 4;
  HTMLMediaElement.NETWORK_EMPTY = M.NETWORK_EMPTY = 0;
  HTMLMediaElement.NETWORK_IDLE = M.NETWORK_IDLE = 1;
  HTMLMediaElement.NETWORK_LOADING = M.NETWORK_LOADING = 2;
  HTMLMediaElement.NETWORK_NO_SOURCE = M.NETWORK_NO_SOURCE = 3;
  def(M, 'networkState', function () { return 0; });
  def(M, 'error', function () { return null; });
  def(M, 'buffered', function () {
    return { length: 0, start: function () { return 0; }, end: function () { return 0; } };
  });
  def(M, 'seeking', function () { return false; });
  function trackList() {
    var list = Object.create(EventTarget.prototype);
    list.length = 0;
    list.onaddtrack = list.onremovetrack = list.onchange = null;
    list.getTrackById = function () { return null; };
    if (typeof Symbol === 'function' && Symbol.iterator) {
      list[Symbol.iterator] = function () { return iterate([]); };
    }
    return list;
  }
  ['textTracks', 'audioTracks', 'videoTracks'].forEach(function (name) {
    def(M, name, function () {
      var key = '__' + name;
      if (!this[key]) hidden(this, key, trackList());
      return this[key];
    });
  });
  def(M, 'videoWidth', function () { return 0; });
  def(M, 'videoHeight', function () { return 0; });
  M.playbackRate = 1;
  M.defaultPlaybackRate = 1;
  M.addTextTrack = function () { return { mode: 'disabled', cues: [] }; };
  global.Audio = function Audio(src) {
    var audio = wrap(host('create_element', 'audio'));
    if (src !== undefined) audio.src = src;
    return audio;
  };
  global.Audio.prototype = tagPrototypes.audio;

  // Interfaces scripts test for with `instanceof` or extend, that no
  // script can make itself. Ones that are constructors in browsers (such
  // as `MediaSource`) are left undefined, so feature tests see they are
  // missing rather than finding a constructor that throws.
  ['SVGAnimatedString', 'SVGAnimatedLength', 'Attr', 'NamedNodeMap', 'Selection', 'CSSRule',
    'CSSStyleRule', 'CSSMediaRule', 'FileList', 'HTMLAllCollection', 'DOMStringMap',
    'ValidityState', 'XPathResult', 'TextTrack', 'TextTrackList', 'TextTrackCue', 'TimeRanges',
    'MediaList', 'CSSRuleList', 'CSSKeyframesRule', 'CSSKeyframeRule', 'CSSSupportsRule',
    'CSSFontFaceRule', 'CSSImportRule', 'DOMRectList', 'HTMLFormControlsCollection',
    'HTMLOptionsCollection', 'RadioNodeList', 'TouchList', 'BeforeUnloadEvent',
    'SVGPathElement', 'SVGCircleElement', 'SVGRectElement', 'SVGLineElement', 'SVGTextElement',
    'SVGUseElement', 'SVGGElement', 'SVGImageElement', 'SVGDefsElement', 'SVGClipPathElement',
    'SVGNumber', 'SVGLength', 'SVGTransform', 'SVGMatrix', 'SVGPoint', 'SVGRect', 'SVGAngle',
    'SVGAnimatedNumber', 'SVGAnimatedRect', 'SVGAnimatedTransformList',
    'SVGAnimatedEnumeration', 'CanvasRenderingContext2D', 'CanvasGradient', 'CanvasPattern',
    'TextMetrics', 'WebGLRenderingContext', 'WebGL2RenderingContext', 'AnimationEffect',
    'AnimationTimeline'].forEach(function (name) {
    if (!global[name]) global[name] = function () { throw new TypeError('Illegal constructor'); };
  });

  // A 2D transformation matrix ([Geometry Interfaces][dommatrix]).
  //
  // [dommatrix]: https://drafts.fxtf.org/geometry/#DOMMatrix
  function DOMMatrix(init) {
    var m = [1, 0, 0, 1, 0, 0];
    if (typeof init === 'string') {
      init = init.replace(/^\s+|\s+$/g, '');
      if (init !== '' && init !== 'none') {
        var parts = /^(matrix|matrix3d)\(([^)]*)\)$/.exec(init);
        var values = parts ? parts[2].split(',').map(Number) : [];
        var expected = parts && parts[1] === 'matrix3d' ? 16 : 6;
        if (values.length !== expected || values.some(isNaN)) {
          throw new DOMException("Failed to parse '" + init + "'", 'SyntaxError');
        }
        m = expected === 16
          ? [values[0], values[1], values[4], values[5], values[12], values[13]]
          : values;
      }
    } else if (init && typeof init.length === 'number' && init.length >= 6) {
      m = init.length === 16
        ? [init[0], init[1], init[4], init[5], init[12], init[13]]
        : [].slice.call(init, 0, 6);
    }
    this.a = this.m11 = +m[0];
    this.b = this.m12 = +m[1];
    this.c = this.m21 = +m[2];
    this.d = this.m22 = +m[3];
    this.e = this.m41 = +m[4];
    this.f = this.m42 = +m[5];
    this.m13 = this.m14 = this.m23 = this.m24 = this.m31 = this.m32 = this.m34 = this.m43 = 0;
    this.m33 = this.m44 = 1;
    this.is2D = true;
  }
  def(DOMMatrix.prototype, 'isIdentity', function () {
    return this.a === 1 && this.b === 0 && this.c === 0 && this.d === 1 &&
      this.e === 0 && this.f === 0;
  });
  DOMMatrix.prototype.multiply = function (o) {
    return new DOMMatrix([
      this.a * o.a + this.c * o.b, this.b * o.a + this.d * o.b,
      this.a * o.c + this.c * o.d, this.b * o.c + this.d * o.d,
      this.a * o.e + this.c * o.f + this.e, this.b * o.e + this.d * o.f + this.f
    ]);
  };
  DOMMatrix.prototype.translate = function (x, y) {
    return this.multiply(new DOMMatrix([1, 0, 0, 1, +x || 0, +y || 0]));
  };
  DOMMatrix.prototype.scale = function (x, y) {
    x = x === undefined ? 1 : +x;
    return this.multiply(new DOMMatrix([x, 0, 0, y === undefined ? x : +y, 0, 0]));
  };
  DOMMatrix.prototype.rotate = function (degrees) {
    var r = (+degrees || 0) * Math.PI / 180, cos = Math.cos(r), sin = Math.sin(r);
    return this.multiply(new DOMMatrix([cos, sin, -sin, cos, 0, 0]));
  };
  DOMMatrix.prototype.inverse = function () {
    var det = this.a * this.d - this.b * this.c;
    if (!det) return new DOMMatrix([NaN, NaN, NaN, NaN, NaN, NaN]);
    return new DOMMatrix([
      this.d / det, -this.b / det, -this.c / det, this.a / det,
      (this.c * this.f - this.d * this.e) / det, (this.b * this.e - this.a * this.f) / det
    ]);
  };
  DOMMatrix.prototype.transformPoint = function (p) {
    var x = (p && +p.x) || 0, y = (p && +p.y) || 0;
    return { x: this.a * x + this.c * y + this.e, y: this.b * x + this.d * y + this.f, z: 0, w: 1 };
  };
  DOMMatrix.prototype.toString = function () {
    return 'matrix(' + [this.a, this.b, this.c, this.d, this.e, this.f].join(', ') + ')';
  };
  global.DOMMatrix = global.DOMMatrixReadOnly = global.WebKitCSSMatrix = DOMMatrix;

  // ----- what the engine's host calls --------------------------------------

  // `Object.prototype.toString` names the class, as `[object Window]`.
  function tag(object, name) {
    Object.defineProperty(object, Symbol.toStringTag, { value: name, configurable: true });
  }
  Object.getOwnPropertyNames(global).forEach(function (name) {
    var type = /^[A-Z]/.test(name) && global[name];
    if (typeof type !== 'function' || !type.prototype) return;
    if (Object.prototype.hasOwnProperty.call(type.prototype, Symbol.toStringTag)) return;
    if (!/\[native code\]/.test(Function.prototype.toString.call(type))) tag(type.prototype, name);
  });
  tag(location, 'Location');
  tag(global.navigator, 'Navigator');
  tag(global.history, 'History');
  tag(global.screen, 'Screen');
  tag(global.performance, 'Performance');
  tag(document, 'HTMLDocument');
  // The engine's module loader takes this as it starts, and pages never see
  // it: `done(text, url)` gets a script's source, or `null`.
  if (global.__luma_loader) {
    global.__luma_loader(function (url, done) {
      try {
        requestScript(url, function (result) {
          var ok = result && typeof result !== 'string' && result[0] >= 200 && result[0] < 300;
          if (!ok) {
            host('log', 'warn', 'module not loaded: ' +
              (typeof result === 'string' ? result : url + ': HTTP ' + (result && result[0])));
          }
          done(ok ? result[3] : null, ok ? result[1] : url);
        });
      } catch (e) {
        later(function () { done(null, url); });
      }
    });
    delete global.__luma_loader;
  }
  Object.defineProperty(global, '__luma', {
    value: {
      // Run due timers, then tell observers what the page looks like now.
      runTimers: function (now) {
        // Observers first: they look at the page as it was last drawn,
        // before this round's timers change it, so they cost no layout.
        if (now > clock) clock = now;
        checkViewObservers();
        var next = runTimers(now);
        // The observers may have set timers.
        for (var i = 0; i < timers.length; i++) {
          if (next < 0 || timers[i].at < next) next = timers[i].at;
        }
        return next;
      },
      // A request finished.
      io: finished,
      // A `<script type=importmap>`.
      importMap: function (text) {
        var map = JSON.parse(text), imports = map && map.imports;
        for (var key in imports) {
          if (typeof imports[key] === 'string') host('import_map', key, imports[key]);
        }
      },
      // An event from the user. Returns false if a listener cancelled it.
      dispatch: function (id, type, x, y) {
        var init = {
          bubbles: true, cancelable: type !== 'input' && type !== 'change',
          clientX: x, clientY: y, view: global
        };
        var target = wrap(id), event;
        function send(event) {
          event.isTrusted = true;
          return dispatch(target, event);
        }
        if (type === 'click') {
          // A click is a press and a release first.
          send(new PointerEvent('pointerdown', init));
          send(new MouseEvent('mousedown', init));
          send(new PointerEvent('pointerup', init));
          send(new MouseEvent('mouseup', init));
          event = new MouseEvent(type, init);
        } else if (type === 'input') {
          event = new global.InputEvent(type, init);
        } else {
          event = new Event(type, init);
        }
        return send(event);
      },
      // A key went down or up on the focused element.
      key: function (id, type, key) {
        var event = new KeyboardEvent(type, {
          bubbles: true, cancelable: true, key: key, code: key, view: global
        });
        event.isTrusted = true;
        return dispatch(wrap(id), event);
      },
      // The viewport changed size.
      resized: function () {
        fire(global, 'resize');
        checkMedia();
        checkViewObservers();
      },
      // The user scrolled an element's contents.
      elementScrolled: function (id) {
        fire(wrap(id), 'scroll');
        checkViewObservers();
      },
      // The viewport scrolled.
      scrolled: function () {
        fire(document, 'scroll', { bubbles: true });
        checkViewObservers();
      },
      // The document is parsed and its scripts have run.
      finish: function () {
        readyState = 'interactive';
        dispatch(document, new Event('readystatechange'));
        dispatch(document, new Event('DOMContentLoaded', { bubbles: true }));
        readyState = 'complete';
        dispatch(document, new Event('readystatechange'));
        dispatch(global, new Event('load'));
        fire(global, 'pageshow');
        checkViewObservers();
      }
    }
  });
})(this, __luma_host);
