# PandaColmena

> Tus agentes de IA, de todos tus computadores, en un solo panal.

<!-- profile-excerpt -->**Centro de mando para agentes de IA** (Claude Code, OpenCode, IA local) repartidos en varios PC Linux: daemon en **Rust** por equipo que mantiene cada agente en su propia PTY y sigue su estado por hooks, statusline y SSE, app de escritorio **GTK4 + libadwaita + VTE** y app **Android (Tauri 2)** que entra por **Tailscale SSH**, con vista de chat sincronizada y avisos en segundo plano. Enrutador que elige agente, modelo y effort según la tarea y tu cuota de Claude, permisos con un botón, papelera de sesiones y botón para liberar la VRAM de los modelos locales. Cero servicios externos.<!-- /profile-excerpt -->

Organiza y controla tus agentes de IA para programar (**Claude Code**, **OpenCode** y otros
programas de terminal) en todos tus computadores desde un solo lugar: una app de escritorio para
Linux (GTK4 + libadwaita) y una app para Android. El celular **no corre ninguna IA**: se conecta a
tus computadores y usa los agentes que corren en ellos.

## Cómo funciona

```
 Escritorio (GTK4)  ──socket / ssh──┐
                                    ├──►  pandacolmenad  (uno por computador)  ──►  agentes en PTY
 Android (Tauri)    ──Tailscale SSH─┘                                                (claude, opencode…)
```

- **`pandacolmenad`** (daemon, Rust): mantiene vivos los agentes en terminales propias (PTY),
  recibe los hooks y la statusline de Claude Code y los eventos de OpenCode para saber en qué
  estado está cada uno (trabajando, pide permiso, listo…), y lo reparte a quien esté mirando.
  Escucha en un socket Unix; los demás equipos llegan por `ssh <equipo> pandacolmenad puente`.
- **`pandacolmena`** (escritorio, Rust + GTK4/libadwaita/VTE): lista de agentes por equipo,
  terminal de cada uno, aprobación de permisos, sesiones recientes, renombrar, papelera y más.
- **`movil/`** (Android, Tauri 2: núcleo en Rust + interfaz web con xterm.js): se conecta a cada
  equipo por **Tailscale SSH** y muestra los agentes. Claude Code y OpenCode se ven como **chat**
  (la conversación, sincronizada, sin tocar la terminal del computador); también se puede abrir
  la terminal. Avisa con notificaciones cuando un agente termina o te necesita.

### Funciones

- Agentes de varios computadores en una sola lista, con su estado en vivo.
- Las sesiones sobreviven a apagar el equipo: vuelven como «Guardado» y se reanudan en su misma
  conversación al abrirlas o al escribirles.
- Aprobar o rechazar permisos con un botón.
- **Enrutador**: al crear un agente, un modelo rápido de OpenCode lee la tarea y elige agente,
  modelo y effort (lo difícil a Claude, lo simple a modelos de OpenCode Go; si vas alto en tus
  límites de Claude, desvía lo que no es difícil). Se ajusta en `~/.config/pandacolmena/enrutador.json`.
- Agentes de IA local (Ollama) y botón para descargarlos de la gráfica.
- Mascota animada opcional (con el programa `mascota`).

## Instalar en Android con Obtainium

1. Instala [Obtainium](https://github.com/ImranR98/Obtainium).
2. Agrega la app con la URL de este repositorio. Obtainium toma la APK de cada versión publicada
   en *Releases* y te avisa de las actualizaciones.
3. Requisitos: [Tailscale](https://tailscale.com) en el celular y en tus computadores, con
   **Tailscale SSH** activado en los computadores (`tailscale set --ssh`) y una ACL que permita
   al celular entrar por el puerto 22. La app usa la autenticación de Tailscale: no guarda claves.
4. En la app, ⚙ → agrega cada computador: nombre, su IP de Tailscale (o nombre MagicDNS) y tu
   usuario en ese equipo.

> En celulares con ahorro de batería agresivo (MagicOS, MIUI…) pon la app en «sin restricciones»
> para que lleguen los avisos con la app cerrada.

## Escritorio (Linux)

Cada versión publica `pandacolmena-<versión>-linux-x86_64.tar.gz` con `pandacolmena` y
`pandacolmenad`. Necesita GTK4, libadwaita ≥ 1.6 y VTE para GTK4.

```sh
cargo build --release          # daemon y app de escritorio
cp target/release/pandacolmena{,d} ~/.local/bin/
```

El daemon como servicio de usuario (`~/.config/systemd/user/pandacolmenad.service`):

```ini
[Unit]
Description=PandaColmena: mantiene vivos los agentes de IA y reporta su estado

[Service]
ExecStart=%h/.local/bin/pandacolmenad
Restart=on-failure
# Al apagar, el daemon se detiene antes que los agentes: quedan guardados y se reanudan después.
KillMode=mixed

[Install]
WantedBy=default.target
```

Para que vea a Claude Code, en `~/.claude/settings.json`: los hooks con
`~/.local/bin/pandacolmenad hook` y la statusline con `~/.local/bin/pandacolmenad estado`.
Otros equipos se agregan en `~/.config/pandacolmena/maquinas` (`Nombre = ssh:<host>`).

## Compilar la app de Android

```sh
cd movil/src-tauri
cargo tauri android build --apk --target aarch64
```

Necesita el SDK y el NDK de Android y `tauri-cli` 2. La firma de la versión release se lee de
`~/.config/pandacolmena-movil/firma.properties` (fuera del repositorio).

## Licencia

MIT

// rust · gtk4 · tauri · android · tailscale · claude-code · opencode
