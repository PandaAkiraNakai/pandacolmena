// PandaColmena móvil: interfaz. Toda la conexión la hace el núcleo en Rust (SSH por Tailscale a
// cada equipo); aquí solo se dibuja y se mandan mensajes del protocolo de PandaColmena.
'use strict';

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

// Sin equipos por defecto: se configuran en la app (⚙). Un equipo guardado por una versión
// anterior sin usuario toma el de la primera vez que lo configures.
const POR_DEFECTO = [];
const MODELOS_CLAUDE = ['Predeterminado', 'opus', 'sonnet', 'haiku', 'fable'];
const MODELOS_HACKIA = ['sec', 'general', 'coder', 'vision', 'auto'];
const TECLAS = {
  esc: '\x1b', tab: '\t', stab: '\x1b[Z', ctrlc: '\x03', enter: '\r',
  arriba: '\x1b[A', abajo: '\x1b[B', der: '\x1b[C', izq: '\x1b[D',
  repag: '\x1b[5~', avpag: '\x1b[6~', uno: '1', dos: '2', tres: '3',
};
const ESTADOS = {
  iniciando: ['Iniciando', 'iniciando'], trabajando: ['Trabajando', 'trabajando'],
  permiso: ['Pide permiso', 'permiso-c'], pregunta: ['Te pregunta', 'pregunta'],
  listo: ['Listo', 'listo'], terminado: ['Terminado', 'terminado'],
  dormido: ['Guardado', 'iniciando'],
};
const TIPOS = { claude: 'Claude', opencode: 'OpenCode', hackia: 'HackIA', terminal: 'Terminal' };

const $ = (s) => document.querySelector(s);
const el = (tag, clase, texto) => {
  const e = document.createElement(tag);
  if (clase) e.className = clase;
  if (texto !== undefined) e.textContent = texto;
  return e;
};

let equipos = cargarEquipos();
let conexion = [];   // [{estado, texto}]
let agentes = [];    // [[Agente]]
let locales = [];    // [[modelo]]
let modelosOC = [];
let actual = null;   // {m, id} del agente abierto
// Claude Code y OpenCode se ven como chat (la conversación, sin tocar la terminal de la laptop);
// los demás (HackIA, terminal) como terminal. El botón ⌨ alterna.
const CON_CHAT = new Set(['claude', 'opencode']);
let modo = 'chat';
let conversacion = [];
let alCarpetas = null;

// ---------------------------------------------------------------- utilidades

function cargarEquipos() {
  try {
    const e = JSON.parse(localStorage.getItem('equipos'));
    if (Array.isArray(e) && e.length) return e.map((x) => ({ usuario: '', ...x }));
  } catch (_) {}
  return POR_DEFECTO;
}

function reiniciarEstado() {
  conexion = equipos.map(() => ({ estado: 'conectando', texto: '' }));
  agentes = equipos.map(() => []);
  locales = equipos.map(() => []);
}

function enviar(m, mensaje) {
  return invoke('enviar', { m, mensaje }).catch((e) => avisar(`${equipos[m]?.nombre}: ${e}`));
}

function aB64(texto) {
  const bytes = new TextEncoder().encode(texto);
  let s = '';
  for (const b of bytes) s += String.fromCharCode(b);
  return btoa(s);
}

function deB64(d) {
  const s = atob(d);
  const u = new Uint8Array(s.length);
  for (let i = 0; i < s.length; i++) u[i] = s.charCodeAt(i);
  return u;
}

function avisar(texto, ms = 4500) {
  const a = el('div', 'aviso', texto);
  $('#avisos').appendChild(a);
  setTimeout(() => a.remove(), ms);
}

function corto(ruta) {
  return ruta.replace(/^\/home\/[^/]+/, '~');
}

function buscar(m, id) {
  return (agentes[m] || []).find((a) => a.id === id);
}

/** El % más alto de los límites de Claude (5 h y 7 días) según lo último que reportó algún agente. */
function usoClaude() {
  const ahora = Date.now() / 1000;
  let ultimo = null;
  for (const a of agentes.flat()) {
    const u = a.uso;
    if (u && (u.cinco_h_pct != null || u.siete_d_pct != null) && (!ultimo || a.cambio > ultimo.cambio)) ultimo = a;
  }
  if (!ultimo) return 0;
  const u = ultimo.uso;
  const vigente = (p, r) => (p == null ? 0 : r && r <= ahora ? 0 : p);
  return Math.max(vigente(u.cinco_h_pct, u.cinco_h_renueva), vigente(u.siete_d_pct, u.siete_d_renueva));
}

// ---------------------------------------------------------------- lista

function dibujarLista() {
  const lista = $('#lista');
  lista.replaceChildren();
  equipos.forEach((eq, m) => {
    const cab = el('div', 'equipo');
    cab.append(el('span', '', eq.nombre.toUpperCase()));
    const c = conexion[m] || {};
    const est = c.estado === 'conectada' ? '' : c.estado === 'caida' ? `sin conexión · ${c.texto}` : 'conectando…';
    cab.append(el('span', 'estado', est));
    lista.append(cab);
    const ags = agentes[m] || [];
    if (!ags.length) {
      lista.append(el('div', 'vacio', c.estado === 'conectada' ? 'Sin agentes' : ''));
      return;
    }
    for (const a of ags) {
      const [txt, cls] = ESTADOS[a.estado.e] || ['', ''];
      const fila = el('div', 'agente' + (a.estado.e === 'permiso' || a.estado.e === 'pregunta' ? ' atencion' : ''));
      fila.append(el('span', 'punto ' + cls, '●'));
      fila.append(el('span', 'nombre', a.externo && a.titulo ? a.titulo : a.nombre));
      fila.append(el('span', 'estado-txt ' + cls, txt + (a.externo ? ' · fuera' : '')));
      const det = [TIPOS[a.tipo] || a.tipo];
      if (a.modelo) det.push(a.modelo.replace(/^opencode-go\//, '').replace(/^claude-/, ''));
      det.push(corto(a.carpeta));
      fila.append(el('span', 'detalle', det.join(' · ')));
      fila.onclick = () => abrir(m, a.id);
      lista.append(fila);
    }
  });
  const hay = locales.some((l) => l.length);
  $('#btn-locales').classList.toggle('oculto', !hay);
}

// ---------------------------------------------------------------- terminal

const term = new Terminal({
  fontFamily: 'monospace',
  fontSize: 12,
  cursorBlink: true,
  scrollback: 5000,
  theme: { background: '#000000', foreground: '#e8e6df', cursor: '#f5b82e' },
});
const ajuste = new FitAddon.FitAddon();
term.loadAddon(ajuste);
let termAbierta = false;

// Respuestas que xterm.js genera solo (a consultas que vienen en el historial del agente): no son
// lo que escribiste y no deben llegarle al agente.
const RESPUESTA_AUTOMATICA = /^(\x1b\[[?>]?[\d;]*[cRnt]|\x1b\[\?[\d;]*\$y|\x1b\][^\x07\x1b]*(\x07|\x1b\\))+$/;
term.onData((d) => {
  if (!actual || RESPUESTA_AUTOMATICA.test(d)) return;
  invoke('datos', { m: actual.m, id: actual.id, d: aB64(d) }).catch(() => {});
});

// Abrir o cerrar el teclado del celular NO cambia el tamaño de la terminal (si lo hiciera, el
// celular tomaría la terminal y la laptop parpadearía con cada teclado). Con el teclado abierto la
// terminal conserva sus filas y queda pegada abajo: se ve el prompt y se esconde lo de arriba.
// Solo un cambio real (girar el celular, otro ancho) se manda, una vez quieta la pantalla.
let altoMaximo = 0;
let anchoVisto = 0;
let filasSinTeclado = 0;
// Tamaño de la pantalla normal (la laptop) que se adoptó: mientras siga vigente no se redimensiona.
let adoptado = null;
let ultimoEnviado = '';
let esperaMedir = null;

function tecladoAbierto() {
  return altoMaximo > 0 && window.innerHeight < altoMaximo - 120;
}

function ajustarLocal() {
  let p = null;
  try { p = ajuste.proposeDimensions(); } catch (_) {}
  if (!p || !p.cols || !p.rows) return;
  // Al girar el celular cambia el ancho: se vuelve a medir la altura sin teclado.
  if (window.innerWidth !== anchoVisto) {
    anchoVisto = window.innerWidth;
    altoMaximo = 0;
    filasSinTeclado = 0;
  }
  if (window.innerHeight >= altoMaximo) altoMaximo = window.innerHeight;
  if (adoptado) {
    if (term.cols !== adoptado[0] || term.rows !== adoptado[1]) term.resize(adoptado[0], adoptado[1]);
    return;
  }
  if (!tecladoAbierto()) filasSinTeclado = p.rows;
  const filas = tecladoAbierto() && filasSinTeclado ? filasSinTeclado : p.rows;
  if (term.cols !== p.cols || term.rows !== filas) term.resize(p.cols, filas);
}

function medir() {
  if (!actual) return;
  ajustarLocal();
  const clave = `${actual.m}:${actual.id}:${term.cols}x${term.rows}`;
  if (clave === ultimoEnviado) return;
  ultimoEnviado = clave;
  if (modo === 'terminal') enviar(actual.m, { m: 'tamano', id: actual.id, cols: term.cols, filas: term.rows, movil: true });
}

function medirLuego() {
  ajustarLocal();
  clearTimeout(esperaMedir);
  esperaMedir = setTimeout(medir, 450);
}

/** El daemon avisa que la terminal cambió de tamaño (la laptop y el celular pueden mirar el mismo
 *  agente; manda quien la usó por última vez). Si es el tamaño de esta pantalla se vuelve a
 *  ajustar; si es el de otra, se adopta tal cual (lo que no cabe queda fuera) para no romperse. */
function tamanoRemoto(cols, filas) {
  cols = Math.max(2, Math.min(500, cols));
  filas = Math.max(2, Math.min(300, filas));
  let propio = null;
  try { propio = ajuste.proposeDimensions(); } catch (_) {}
  if (propio && propio.cols === cols && (propio.rows === filas || filas === filasSinTeclado)) {
    adoptado = null;
    ajustarLocal();
  } else {
    adoptado = [cols, filas];
    ultimoEnviado = '';
    term.clear();
    term.resize(cols, filas);
  }
}

// ---- Deslizar el dedo para subir y bajar. Claude Code y OpenCode dibujan su propia pantalla y se
// mueven con la rueda del mouse: si el agente la acepta se le manda la rueda; si no, se mueve el
// historial de la terminal.
let toqueY = null;
let acumulado = 0;
function rueda(arriba, lineas) {
  if (!actual) return;
  if (term.modes.mouseTrackingMode !== 'none') {
    const b = arriba ? 64 : 65;
    const x = Math.max(1, Math.floor(term.cols / 2));
    const y = Math.max(1, Math.floor(term.rows / 2));
    let s = '';
    for (let i = 0; i < lineas; i++) s += `\x1b[<${b};${x};${y}M`;
    invoke('datos', { m: actual.m, id: actual.id, d: aB64(s) });
  } else {
    term.scrollLines(arriba ? -lineas : lineas);
  }
}
const zonaTerm = document.getElementById('term');
let toqueX = null;
let eje = null;
zonaTerm.addEventListener('touchstart', (e) => {
  if (e.touches.length === 1) { toqueY = e.touches[0].clientY; toqueX = e.touches[0].clientX; acumulado = 0; eje = null; }
}, { passive: true });
zonaTerm.addEventListener('touchmove', (e) => {
  if (toqueY === null || e.touches.length !== 1) return;
  if (!eje) {
    const dx = Math.abs(e.touches[0].clientX - toqueX);
    const dy = Math.abs(e.touches[0].clientY - toqueY);
    if (dx < 8 && dy < 8) return;
    eje = dx > dy ? 'x' : 'y';
  }
  if (eje === 'x') return;
  const y = e.touches[0].clientY;
  acumulado += y - toqueY;
  toqueY = y;
  const alto = Math.max(8, zonaTerm.clientHeight / Math.max(1, term.rows));
  const lineas = Math.trunc(acumulado / alto);
  if (lineas !== 0) {
    // Dedo hacia abajo = ver lo anterior (como en cualquier lista del celular).
    rueda(lineas > 0, Math.min(Math.abs(lineas), 10));
    acumulado -= lineas * alto;
  }
  e.preventDefault();
}, { passive: false });
zonaTerm.addEventListener('touchend', () => { toqueY = null; }, { passive: true });

function abrir(m, id) {
  const a = buscar(m, id);
  if (!a) return;
  if (a.externo && !CON_CHAT.has(a.tipo)) {
    avisar('Es una sesión abierta fuera de PandaColmena: se maneja desde su propia ventana.');
    return;
  }
  soltarActual();
  actual = { m, id };
  $('#vista-lista').classList.remove('activa');
  $('#vista-terminal').classList.add('activa');
  ponerModo(CON_CHAT.has(a.tipo) ? 'chat' : 'terminal');
  dibujarTerminal();
}

function soltarActual() {
  if (!actual) return;
  if (modo === 'chat') enviar(actual.m, { m: 'soltarconversacion', id: actual.id });
  else enviar(actual.m, { m: 'soltar', id: actual.id });
}

/** Chat: pide la conversación. Terminal: se engancha como pantalla de celular (no le cambia el
 *  tamaño a la laptop: se adapta y se recorre hacia los lados). */
function ponerModo(nuevo) {
  if (!actual) return;
  const { m, id } = actual;
  modo = nuevo;
  $('#pantalla').classList.add('oculto');
  $('#chat').classList.toggle('oculto', modo !== 'chat');
  $('#term').classList.toggle('oculto', modo === 'chat');
  $('#btn-modo').textContent = modo === 'chat' ? '⌨' : '💬';
  $('#btn-modo').title = modo === 'chat' ? 'Ver la terminal' : 'Ver como chat';
  adoptado = null;
  if (modo === 'chat') {
    conversacion = [];
    $('#chat').replaceChildren(el('div', 'vacio-chat', 'Cargando la conversación…'));
    enviar(m, { m: 'conversacion', id });
  } else {
    if (!termAbierta) {
      term.open($('#term'));
      termAbierta = true;
    }
    term.reset();
    ajustarLocal();
    ultimoEnviado = `${m}:${id}:${term.cols}x${term.rows}`;
    // El daemon manda primero el tamaño vigente y lo que el agente ya mostró.
    enviar(m, { m: 'adjuntar', id, cols: term.cols, filas: term.rows, movil: true });
  }
}

$('#btn-modo').onclick = () => {
  if (!actual) return;
  soltarActual();
  ponerModo(modo === 'chat' ? 'terminal' : 'chat');
};

// ---- Chat: markdown sencillo (bloques de código, `código`, **negrita**) sin HTML del agente.
function escapar(t) {
  return t.replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));
}
function markdown(t) {
  const partes = t.split(/```[^\n]*\n?/);
  return partes.map((p, i) => {
    if (i % 2 === 1) return `<pre><code>${escapar(p.replace(/\n$/, ''))}</code></pre>`;
    return escapar(p)
      .replace(/`([^`\n]+)`/g, '<code>$1</code>')
      .replace(/\*\*([^*\n]+)\*\*/g, '<b>$1</b>')
      .replace(/^#{1,6} (.*)$/gm, '<b>$1</b>')
      .replace(/\n/g, '<br>');
  }).join('');
}
function burbuja(msg) {
  const d = el('div', 'msg ' + msg.rol);
  if (msg.rol === 'asistente') d.innerHTML = markdown(msg.texto);
  else d.textContent = msg.rol === 'herramienta' ? '⚙ ' + msg.texto : msg.texto;
  return d;
}
function conversacionRecibida(desde, mensajes) {
  // Llegó desalineado (se perdió un tramo): se pide la conversación completa otra vez.
  if (desde > conversacion.length && actual) {
    enviar(actual.m, { m: 'soltarconversacion', id: actual.id });
    setTimeout(() => actual && enviar(actual.m, { m: 'conversacion', id: actual.id }), 300);
    return;
  }
  const chat = $('#chat');
  const abajo = chat.scrollHeight - chat.scrollTop - chat.clientHeight < 80;
  if (!conversacion.length) chat.replaceChildren();
  conversacion = conversacion.slice(0, desde).concat(mensajes);
  while (chat.children.length > desde) chat.lastChild.remove();
  for (const msg of mensajes) chat.append(burbuja(msg));
  if (!conversacion.length) chat.replaceChildren(el('div', 'vacio-chat', 'Todavía no hay mensajes.'));
  if (abajo || desde === 0) chat.scrollTop = chat.scrollHeight;
}

function cerrarTerminal() {
  soltarActual();
  actual = null;
  $('#vista-terminal').classList.remove('activa');
  $('#vista-lista').classList.add('activa');
  dibujarLista();
}

function dibujarTerminal() {
  if (!actual) return;
  const a = buscar(actual.m, actual.id);
  if (!a) {
    avisar('El agente ya no existe.');
    history.back();
    return;
  }
  const [txt] = ESTADOS[a.estado.e] || [''];
  $('#btn-modo').classList.toggle('oculto', !CON_CHAT.has(a.tipo) || a.externo);
  $('#t-nombre').textContent = a.nombre;
  const sub = [equipos[actual.m].nombre, txt, TIPOS[a.tipo]];
  if (a.modelo) sub.push(a.modelo.replace(/^opencode-go\//, ''));
  $('#t-sub').textContent = sub.join(' · ');
  $('#indicador').classList.toggle('oculto', !(modo === 'chat' && a.estado.e === 'trabajando'));
  $('#texto').disabled = !!a.externo;
  $('#texto').placeholder = a.externo ? 'Sesión abierta fuera de PandaColmena: solo lectura' : 'Escribe un mensaje…';
  const p = a.estado.e === 'permiso' && a.permiso;
  $('#permiso').classList.toggle('oculto', !p);
  if (p) $('#permiso-txt').textContent = `${a.permiso.accion}: ${a.permiso.detalle}`;
}

document.querySelectorAll('[data-tecla]').forEach((b) => {
  b.onclick = () => {
    if (actual) invoke('datos', { m: actual.m, id: actual.id, d: aB64(TECLAS[b.dataset.tecla]) });
  };
});

/** Responde un permiso; aprobar pide la huella (si está activada). */
async function responder(m, id, r, texto = null) {
  const a = buscar(m, id);
  // Un aviso viejo no debe responder otra cosa: el agente tiene que seguir pidiendo ese permiso.
  const pide = a && a.estado.e === 'permiso' && a.permiso;
  const actualTxt = pide ? `${a.permiso.accion} ${a.permiso.detalle}`.trim() : '';
  if (!pide || (texto !== null && texto.trim() !== actualTxt)) {
    avisar('Ese permiso ya se resolvió o cambió: revisa el agente.');
    return;
  }
  const aprobar = r !== 'rechazar';
  if (aprobar && !(await verificarHuella('Aprobar el permiso del agente'))) return;
  enviar(m, { m: 'responder', id, aprobar, siempre: r === 'siempre' });
}

document.querySelectorAll('[data-resp]').forEach((b) => {
  b.onclick = () => {
    if (actual) responder(actual.m, actual.id, b.dataset.resp);
  };
});

$('#escribir').onsubmit = (ev) => {
  ev.preventDefault();
  const t = $('#texto').value;
  if (!actual || !t.trim()) return;
  const { m, id } = actual;
  // Texto y Enter por separado: así Claude Code no lo toma como pegado con salto de línea.
  invoke('datos', { m, id, d: aB64(t) });
  setTimeout(() => invoke('datos', { m, id, d: aB64('\r') }), 80);
  $('#texto').value = '';
};
$('#texto').addEventListener('keydown', (ev) => {
  if (ev.key === 'Enter' && !ev.shiftKey) {
    ev.preventDefault();
    $('#escribir').requestSubmit();
  }
});

$('#btn-volver').onclick = () => history.back();
$('#btn-renombrar').onclick = () => {
  const a = actual && buscar(actual.m, actual.id);
  if (!a) return;
  const n = prompt('Nuevo nombre', a.nombre);
  if (n && n.trim()) enviar(actual.m, { m: 'renombrar', id: a.id, nombre: n.trim() });
};
$('#btn-detener').onclick = () => {
  const a = actual && buscar(actual.m, actual.id);
  if (!a) return;
  if (confirm(`¿Detener «${a.nombre}»? Si es Claude, la conversación queda guardada.`)) {
    enviar(actual.m, { m: 'terminar', id: a.id });
    history.back();
  }
};
window.addEventListener('resize', medirLuego);
if (window.visualViewport) window.visualViewport.addEventListener('resize', medirLuego);

// Atrás de Android: de la terminal vuelve a la lista.
window.addEventListener('popstate', () => {
  if (actual) cerrarTerminal();
});

// ---------------------------------------------------------------- nuevo agente

let carpetaElegida = '~';
let carpetaNavegando = '~';

function llenarModelos() {
  const tipo = $('#n-tipo').value;
  const l = tipo === 'claude' ? MODELOS_CLAUDE
    : tipo === 'opencode' ? ['Predeterminado', ...modelosOC]
    : tipo === 'hackia' ? MODELOS_HACKIA : ['—'];
  $('#n-modelo').replaceChildren(...l.map((x) => el('option', '', x)));
  $('#n-modelo').disabled = tipo === 'terminal';
}

function pedirCarpetas(ruta) {
  enviar(Number($('#n-equipo').value), { m: 'carpetas', ruta });
}

alCarpetas = (m, ruta, hijas) => {
  if (m !== Number($('#n-equipo').value)) return;
  carpetaNavegando = ruta;
  $('#ex-ruta').textContent = corto(ruta);
  $('#ex-lista').replaceChildren(...hijas.map((h) => {
    const li = el('li', '', '📁 ' + h);
    li.onclick = () => pedirCarpetas(ruta.replace(/\/$/, '') + '/' + h);
    return li;
  }));
  if (!hijas.length) $('#ex-lista').append(el('li', 'vacio', 'Sin subcarpetas'));
};

function abrirNuevo(tarea = '', m = 0) {
  $('#n-equipo').replaceChildren(...equipos.map((e, i) => {
    const o = el('option', '', e.nombre);
    o.value = i;
    return o;
  }));
  $('#n-equipo').value = String(m);
  carpetaElegida = '~';
  $('#n-carpeta').textContent = '~';
  $('#explorador').classList.add('oculto');
  $('#n-tarea').value = tarea;
  $('#n-nombre').value = '';
  llenarModelos();
  $('#dlg-nuevo').showModal();
}
$('#btn-nuevo').onclick = () => abrirNuevo();
$('#n-equipo').onchange = () => {
  carpetaElegida = '~';
  $('#n-carpeta').textContent = '~';
  $('#explorador').classList.add('oculto');
};
$('#n-auto').onchange = () => $('#n-manual').classList.toggle('oculto', $('#n-auto').checked);
$('#n-tipo').onchange = llenarModelos;
$('#n-carpeta').onclick = () => {
  $('#explorador').classList.toggle('oculto');
  pedirCarpetas(carpetaElegida);
};
$('#ex-subir').onclick = () => pedirCarpetas(carpetaNavegando.replace(/\/[^/]+\/?$/, '') || '/');
$('#ex-casa').onclick = () => pedirCarpetas('~');
$('#ex-usar').onclick = () => {
  carpetaElegida = carpetaNavegando;
  $('#n-carpeta').textContent = corto(carpetaElegida);
  $('#explorador').classList.add('oculto');
};

$('#form-nuevo').addEventListener('submit', (ev) => {
  if (ev.submitter?.value !== 'lanzar') return;
  const m = Number($('#n-equipo').value);
  const tarea = $('#n-tarea').value.trim();
  const nombre = $('#n-nombre').value.trim() || null;
  if ($('#n-auto').checked) {
    if (!tarea) {
      ev.preventDefault();
      avisar('Escribe la tarea: con ella se elige el modelo.');
      return;
    }
    enviar(m, { m: 'crearauto', carpeta: carpetaElegida, nombre, tarea, uso: usoClaude() });
    avisar('Eligiendo el modelo…');
  } else {
    const modelo = $('#n-modelo').value;
    enviar(m, {
      m: 'crear', tipo: $('#n-tipo').value, carpeta: carpetaElegida, nombre,
      modelo: ['Predeterminado', '—'].includes(modelo) ? null : modelo,
      tarea: tarea || null, reanudar: null, esfuerzo: null,
    });
  }
});

// ---------------------------------------------------------------- IA locales y equipos

$('#btn-locales').onclick = () => {
  const l = locales.map((x, m) => (x.length ? `${x.join(', ')} en ${equipos[m].nombre}` : '')).filter(Boolean);
  if (confirm(`¿Apagar las IA locales? Se cierran los agentes HackIA y se descarga de la gráfica: ${l.join('; ')}.`)) {
    equipos.forEach((_, m) => enviar(m, { m: 'apagarlocales' }));
  }
};

function filaEquipo(e = { nombre: '', host: '', usuario: '' }) {
  const f = el('div', 'eq');
  const n = el('input');
  n.value = e.nombre;
  n.placeholder = 'Nombre';
  const h = el('input');
  h.value = e.host;
  h.placeholder = 'IP o nombre';
  h.autocapitalize = 'off';
  const u = el('input');
  u.value = e.usuario || '';
  u.placeholder = 'Usuario';
  u.autocapitalize = 'off';
  const q = el('button', 'icono peligro', '✕');
  q.type = 'button';
  q.onclick = () => f.remove();
  f.append(n, h, u, q);
  return f;
}

$('#btn-ajustes').onclick = () => {
  $('#a-huella').checked = huellaActiva();
  $('#a-huella').disabled = !hayBiometria;
  $('#a-equipos').replaceChildren(...equipos.map((e) => filaEquipo(e)));
  $('#dlg-ajustes').showModal();
};
$('#a-agregar').onclick = () => $('#a-equipos').append(filaEquipo());
$('#dlg-ajustes').addEventListener('close', async () => {
  if ($('#dlg-ajustes').returnValue !== 'guardar') return;
  const quiere = $('#a-huella').checked;
  // Apagar la huella exige la huella (si no, cualquiera podría apagarla).
  if (!quiere && huellaActiva() && !(await verificarHuella('Desactivar el bloqueo con huella'))) {
    avisar('La huella sigue activa.');
  } else {
    localStorage.setItem('huella', quiere ? 'si' : 'no');
  }
  const nuevos = [...$('#a-equipos').children]
    .map((f) => ({ nombre: f.children[0].value.trim(), host: f.children[1].value.trim(), usuario: f.children[2].value.trim() }))
    .filter((e) => e.nombre && e.host && e.usuario);
  if (!nuevos.length) return;
  equipos = nuevos;
  localStorage.setItem('equipos', JSON.stringify(equipos));
  conectar();
});

// ---------------------------------------------------------------- huella

// Sin huella ni PIN en el celular no se bloquea (no se podría desbloquear nunca).
let hayBiometria = false;
async function revisarBiometria() {
  try {
    const s = await invoke('plugin:biometric|status');
    hayBiometria = !!(s && s.isAvailable);
  } catch (_) {
    hayBiometria = false;
  }
  return hayBiometria;
}
function huellaActiva() {
  return hayBiometria && localStorage.getItem('huella') !== 'no';
}

let desbloqueada = false;
let ocultaDesde = 0;
let ultimaHuella = 0;

/** Pide la huella (o el PIN del celular). Sin huella activada, deja pasar. Una verificación sirve
 *  por 15 segundos (así desbloquear y aprobar desde un aviso no la piden dos veces). */
async function verificarHuella(motivo) {
  if (!huellaActiva()) return true;
  if (Date.now() - ultimaHuella < 15000) return true;
  try {
    await invoke('plugin:biometric|authenticate', {
      reason: motivo,
      allowDeviceCredential: true,
      title: 'PandaColmena',
      cancelTitle: 'Cancelar',
    });
    ultimaHuella = Date.now();
    return true;
  } catch (e) {
    avisar('No se verificó la huella.');
    return false;
  }
}

async function desbloquear() {
  if (await verificarHuella('Desbloquear PandaColmena')) {
    desbloqueada = true;
    $('#bloqueo').classList.add('oculto');
  }
}
function bloquear() {
  if (!huellaActiva()) return;
  desbloqueada = false;
  ultimaHuella = 0;
  // Nada abierto queda encima del bloqueo.
  document.querySelectorAll('dialog[open]').forEach((d) => d.close());
  if (document.activeElement) document.activeElement.blur();
  $('#bloqueo').classList.remove('oculto');
  desbloquear();
}
$('#btn-desbloquear').onclick = desbloquear;
// Al volver a la app después de más de 2 minutos, se vuelve a bloquear.
document.addEventListener('visibilitychange', () => {
  if (document.hidden) ocultaDesde = Date.now();
  else if (ocultaDesde && Date.now() - ocultaDesde > 120000) bloquear();
});

// ---------------------------------------------------------------- avisos con botones

// Aprobar / Siempre / Rechazar desde el aviso de Android: abre la app, pide la huella y responde.
listen('pc-accion', ({ payload: { accion, extra } }) => {
  if (!['aprobar', 'siempre', 'rechazar'].includes(accion) || !extra) return;
  const m = Number(extra.m);
  const id = Number(extra.id);
  setTimeout(() => responder(m, id, accion, typeof extra.texto === 'string' ? extra.texto : null), 300);
});

// ---------------------------------------------------------------- historial, pendientes, uso

let historial = [];
let pendientes = [];
const uso = [];

function fecha(t) {
  const d = new Date(t * 1000);
  const hoy = new Date();
  const hora = d.toLocaleTimeString('es', { hour: '2-digit', minute: '2-digit' });
  if (d.toDateString() === hoy.toDateString()) return `hoy ${hora}`;
  return `${d.toLocaleDateString('es', { day: 'numeric', month: 'short' })} ${hora}`;
}

function abrirDialogo(id) {
  $(id).showModal();
}
document.querySelectorAll('.cerrar-dlg').forEach((b) => { b.onclick = () => b.closest('dialog').close(); });

$('#btn-historial').onclick = () => {
  historial = equipos.map(() => null);
  dibujarHistorial();
  equipos.forEach((_, m) => enviar(m, { m: 'historial' }));
  abrirDialogo('#dlg-historial');
};

function dibujarHistorial() {
  const c = $('#historial');
  c.replaceChildren();
  equipos.forEach((eq, m) => {
    c.append(el('div', 'grupo', eq.nombre.toUpperCase()));
    const l = historial[m];
    if (l === null || l === undefined) {
      c.append(el('div', 'vacio', conexion[m]?.estado === 'conectada' ? 'Cargando…' : 'Sin conexión'));
      return;
    }
    if (!l.length) c.append(el('div', 'vacio', 'Sin conversaciones'));
    for (const s of l) {
      const it = el('div', 'item');
      it.append(el('div', 't', s.titulo || '(sin título)'));
      it.append(el('div', 's', `${TIPOS[s.herramienta] || s.herramienta} · ${fecha(s.fecha)} · ${corto(s.carpeta)}`));
      const fila = el('div', 'fila');
      const b = el('button', 'principal', 'Reanudar');
      b.onclick = () => {
        enviar(m, { m: 'crear', tipo: s.herramienta, carpeta: s.carpeta, nombre: s.titulo.slice(0, 40) || null,
          modelo: null, tarea: null, reanudar: s.id, esfuerzo: null });
        $('#dlg-historial').close();
        avisar(`Reanudando «${s.titulo.slice(0, 40)}» en ${eq.nombre}…`);
      };
      fila.append(b);
      it.append(fila);
      c.append(it);
    }
  });
}

// Los pendientes de mem están sincronizados entre equipos: se piden al primero conectado.
function equipoConectado() {
  const m = conexion.findIndex((c) => c && c.estado === 'conectada');
  return m < 0 ? null : m;
}
$('#btn-pendientes').onclick = () => {
  const m = equipoConectado();
  $('#pendientes').replaceChildren(el('div', 'vacio', m === null ? 'Sin conexión' : 'Cargando…'));
  if (m !== null) enviar(m, { m: 'pendientes' });
  abrirDialogo('#dlg-pendientes');
};
function dibujarPendientes(m) {
  const c = $('#pendientes');
  c.replaceChildren();
  if (!pendientes.length) c.append(el('div', 'vacio', 'No hay pendientes.'));
  for (const p of pendientes) {
    const it = el('div', 'item');
    it.append(el('div', 't', p.titulo));
    it.append(el('div', 's', [p.prioridad, p.vence ? `vence ${p.vence}` : '', p.estado === 'en_progreso' ? 'en progreso' : ''].filter(Boolean).join(' · ')));
    const fila = el('div', 'fila');
    const agente = el('button', 'principal', 'Hacer con un agente');
    agente.onclick = () => {
      $('#dlg-pendientes').close();
      abrirNuevo(p.titulo, m);
    };
    const hecho = el('button', '', '✓ Hecho');
    hecho.onclick = () => {
      if (!confirm(`¿Marcar como hecho «${p.titulo}»?`)) return;
      enviar(m, { m: 'pendientehecho', id: p.id });
      pendientes = pendientes.filter((x) => x.id !== p.id);
      dibujarPendientes(m);
    };
    fila.append(agente, hecho);
    it.append(fila);
    c.append(it);
  }
}

$('#btn-uso').onclick = () => {
  uso.length = 0;
  $('#uso').replaceChildren(el('div', 'vacio', 'Cargando…'));
  equipos.forEach((_, m) => enviar(m, { m: 'uso' }));
  abrirDialogo('#dlg-uso');
};

function color(p) {
  return p < 60 ? 'var(--verde)' : p < 85 ? 'var(--ambar)' : 'var(--rojo)';
}

/** Gráfico SVG de los últimos 7 días: límite de 5 h y de 7 días de Claude. */
function grafico(muestras) {
  const ns = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(ns, 'svg');
  svg.setAttribute('viewBox', '0 0 700 160');
  svg.setAttribute('preserveAspectRatio', 'none');
  svg.classList.add('grafico');
  const ahora = Date.now() / 1000;
  const desde = ahora - 7 * 86400;
  const x = (t) => ((t - desde) / (ahora - desde)) * 700;
  const y = (p) => 150 - (Math.min(100, Math.max(0, p)) / 100) * 140;
  for (const p of [0, 50, 100]) {
    const l = document.createElementNS(ns, 'line');
    l.setAttribute('x1', 0); l.setAttribute('x2', 700); l.setAttribute('y1', y(p)); l.setAttribute('y2', y(p));
    l.setAttribute('stroke', '#262626'); l.setAttribute('stroke-width', 1);
    svg.append(l);
  }
  for (const [campo, col] of [['siete_d', '#bb9af7'], ['cinco_h', '#f5b82e']]) {
    const pts = muestras.filter((s) => s[campo] != null).map((s) => `${x(s.t).toFixed(1)},${y(s[campo]).toFixed(1)}`);
    if (pts.length < 2) continue;
    const pl = document.createElementNS(ns, 'polyline');
    pl.setAttribute('points', pts.join(' '));
    pl.setAttribute('fill', 'none'); pl.setAttribute('stroke', col); pl.setAttribute('stroke-width', 2.5);
    pl.setAttribute('vector-effect', 'non-scaling-stroke');
    svg.append(pl);
  }
  return svg;
}

function dibujarUso() {
  const c = $('#uso');
  c.replaceChildren();
  // Los límites de Claude son de la cuenta: se juntan las muestras de todos los equipos.
  const muestras = uso.filter(Boolean).flatMap((u) => u.muestras).sort((a, b) => a.t - b.t);
  const ultima = muestras[muestras.length - 1];
  c.append(el('div', 'grupo', 'CLAUDE'));
  if (!ultima) {
    c.append(el('div', 'vacio', 'Todavía no hay datos: se anotan mientras usas Claude con PandaColmena.'));
  } else {
    const ahora = Date.now() / 1000;
    for (const [campo, nombre, renueva] of [['cinco_h', 'Límite de 5 horas', 'cinco_h_renueva'], ['siete_d', 'Límite de 7 días', 'siete_d_renueva']]) {
      let p = ultima[campo];
      if (p == null) continue;
      if (ultima[renueva] && ultima[renueva] <= ahora) p = 0;
      const it = el('div', 'item');
      it.append(el('div', 't', `${nombre}: ${Math.round(p)} %`));
      const b = el('div', 'barra-uso');
      const r = el('div');
      r.style.width = `${Math.min(100, p)}%`;
      r.style.background = color(p);
      b.append(r);
      it.append(b);
      if (ultima[renueva] && ultima[renueva] > ahora) it.append(el('div', 's', `Se renueva ${fecha(ultima[renueva])}`));
      c.append(it);
    }
    const g = el('div', 'item');
    g.append(el('div', 't', 'Últimos 7 días'));
    g.append(grafico(muestras));
    const ley = el('div', 'leyenda');
    ley.innerHTML = '<span><b style="background:#f5b82e"></b>5 horas</span><span><b style="background:#bb9af7"></b>7 días</span>';
    g.append(ley);
    c.append(g);
  }
  c.append(el('div', 'grupo', 'OPENCODE'));
  uso.forEach((u, m) => {
    if (!u || !u.opencode || !u.opencode.disponible) return;
    const o = u.opencode;
    const it = el('div', 'item');
    it.append(el('div', 't', equipos[m].nombre));
    it.append(el('div', 's', `Hoy US$ ${o.hoy.toFixed(2)} · 7 días US$ ${o.semana.toFixed(2)} · 30 días US$ ${o.mes.toFixed(2)}`));
    c.append(it);
  });
}

// ---------------------------------------------------------------- adjuntar

$('#btn-adjuntar').onclick = () => {
  if (!actual) return;
  $('#archivo').value = '';
  $('#archivo').click();
};

/** Las fotos se achican (máx. 1800 px, JPEG) para que lleguen rápido; el resto va tal cual. */
async function prepararArchivo(f) {
  if (f.type.startsWith('image/') && f.type !== 'image/gif') {
    const img = await createImageBitmap(f);
    const k = Math.min(1, 1800 / Math.max(img.width, img.height));
    const cv = document.createElement('canvas');
    cv.width = Math.round(img.width * k);
    cv.height = Math.round(img.height * k);
    cv.getContext('2d').drawImage(img, 0, 0, cv.width, cv.height);
    const blob = await new Promise((r) => cv.toBlob(r, 'image/jpeg', 0.85));
    return { nombre: f.name.replace(/\.[^.]+$/, '') + '.jpg', blob };
  }
  return { nombre: f.name, blob: f };
}

$('#archivo').onchange = async () => {
  const f = $('#archivo').files[0];
  if (!f || !actual) return;
  const { m, id } = actual; // el agente de ahora, aunque cambies mientras se prepara
  try {
    let { nombre, blob } = await prepararArchivo(f).catch(() => ({ nombre: f.name, blob: f }));
    if (!blob) blob = f;
    if (blob.size > 5 * 1024 * 1024) {
      avisar('El archivo es muy grande (máximo 5 MB).');
      return;
    }
    const datos = await new Promise((r, x) => {
      const fr = new FileReader();
      fr.onload = () => r(String(fr.result).split(',')[1] || '');
      fr.onerror = () => x(fr.error);
      fr.readAsDataURL(blob);
    });
    avisar(`Enviando ${nombre}…`);
    enviar(m, { m: 'archivo', id, nombre, datos });
  } catch (e) {
    avisar(`No se pudo leer el archivo: ${e}`);
  }
};

// ---------------------------------------------------------------- eventos del núcleo

function mensaje(m, msg) {
  switch (msg.m) {
    case 'agentes':
      agentes[m] = msg.lista;
      dibujarLista();
      if (actual && actual.m === m) dibujarTerminal();
      break;
    case 'aviso':
      if (!document.hidden) avisar(`${msg.titulo}${msg.texto ? ' · ' + msg.texto : ''}`);
      break;
    case 'error':
      avisar(`${equipos[m] ? equipos[m].nombre : 'Equipo'}: ${msg.texto}`, 7000);
      break;
    case 'historial':
      historial[m] = msg.sesiones;
      dibujarHistorial();
      break;
    case 'pendientes':
      pendientes = msg.lista;
      dibujarPendientes(m);
      break;
    case 'uso':
      uso[m] = msg;
      dibujarUso();
      break;
    case 'archivoguardado':
      if (actual && actual.m === m && actual.id === msg.id) {
        const t = $('#texto');
        t.value = (t.value ? t.value.trimEnd() + ' ' : '') + msg.ruta + ' ';
        t.focus();
        avisar('Archivo listo: su ruta quedó en tu mensaje.');
      }
      break;
    case 'enrutado':
      avisar(`Enrutador (${equipos[m].nombre}): ${msg.explicacion}`, 8000);
      break;
    case 'modelos':
      if (msg.opencode.length) modelosOC = msg.opencode;
      break;
    case 'locales':
      locales[m] = msg.modelos;
      dibujarLista();
      break;
    case 'carpetas':
      alCarpetas(m, msg.ruta, msg.hijas);
      break;
    case 'pantalla':
      if (actual && actual.m === m && actual.id === msg.id && modo === 'chat') {
        $('#pantalla').classList.toggle('oculto', !msg.texto);
        $('#pantalla-txt').textContent = msg.texto;
        const p = $('#pantalla-txt');
        p.scrollTop = p.scrollHeight;
      }
      break;
    case 'conversacion':
      if (actual && actual.m === m && actual.id === msg.id && modo === 'chat') conversacionRecibida(msg.desde, msg.mensajes);
      break;
    case 'tamano':
      if (actual && actual.m === m && actual.id === msg.id) tamanoRemoto(msg.cols, msg.filas);
      break;
    default:
      break;
  }
}

listen('pc-conexion', ({ payload: { m, estado, texto } }) => {
  conexion[m] = { estado, texto };
  if (estado === 'conectada') {
    if (!modelosOC.length) enviar(m, { m: 'modelos' });
    // Al reconectar se vuelve a pedir lo que estaba abierto.
    if (actual && actual.m === m) ponerModo(modo);
  } else {
    agentes[m] = [];
    locales[m] = [];
  }
  dibujarLista();
});
listen('pc-mensaje', ({ payload: { m, msg } }) => mensaje(m, msg));
listen('pc-datos', ({ payload: { m, id, d } }) => {
  if (actual && actual.m === m && actual.id === id) term.write(deB64(d));
});

document.addEventListener('visibilitychange', () => {
  invoke('visible', { v: !document.hidden });
  if (!document.hidden && actual) {
    ultimoEnviado = '';
    setTimeout(medir, 300);
  }
});

function conectar() {
  reiniciarEstado();
  dibujarLista();
  invoke('conectar', { equipos });
}

invoke('visible', { v: true });
history.replaceState({}, '');
conectar();
(async () => {
  await revisarBiometria();
  if (huellaActiva()) {
    bloquear();
    while (!desbloqueada) await new Promise((r) => setTimeout(r, 300));
  }
  // Primera vez (o equipos sin usuario): se abre la configuración.
  if (!equipos.length || equipos.some((e) => !e.usuario)) $('#btn-ajustes').click();
})();
// Al abrir una terminal se agrega un paso al historial, así «atrás» de Android vuelve a la lista.
const abrirOriginal = abrir;
// eslint-disable-next-line no-global-assign
abrir = (m, id) => {
  abrirOriginal(m, id);
  if (actual && actual.m === m && actual.id === id) history.pushState({ terminal: true }, '');
};
