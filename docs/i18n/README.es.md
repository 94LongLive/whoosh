[English](../../README.md) | [简体中文](README.zh-CN.md) | [日本語](README.ja.md) | [한국어](README.ko.md) | **Español** | [Deutsch](README.de.md) | [Français](README.fr.md)

# whoosh!

> Herramienta multiplataforma de transferencia P2P de archivos sin servidores de retransmisión oficiales y colaboración entre dispositivos (Protocol · Signaling · Web · Desktop).

`whoosh!` une **transferencias P2P entre redes desde el navegador sin instalación mediante código QR** con **transferencias nativas en red local (LAN) a máxima velocidad**, impulsado por un núcleo modular compatible también con KVM multi-monitor y enlaces directos sin conexión por USB o Bluetooth.

---

## Arquitectura del Repositorio

Este repositorio de código abierto incluye el protocolo central, el servidor de señalización sin estado, el portal web y el cliente de escritorio:

```text
whoosh/
├── crates/
│   ├── whoosh-protocol/   # Protocolo de red, Room IDs de 128 bits, derivación cero-conocimiento HKDF / ChaCha20-Poly1305
│   ├── whoosh-core/       # Identidad y confianza TOFU Ed25519, descubrimiento mDNS, transferencia AEAD 256KB con reanudación
│   ├── whoosh-kvm/        # Relé KVM de baja latencia y arrastre entre pantallas (CoreGraphics / SendInput)
│   └── whoosh-hwlink/     # Detección de enlaces USB (ADB / usbmuxd) y hardware sin conexión
├── apps/
│   ├── signaling/         # Servidor WebSocket de señalización sin estado y autoalojable (Axum + Docker)
│   ├── web/               # whoosh! Web: portal QR con React + WebRTC + Service Worker
│   └── desktop/           # whoosh! Desktop: cliente nativo de escritorio (macOS / Windows / Linux)
├── docs/                  # PRD, especificaciones técnicas, diseño y documentación multilingüe
└── scripts/               # Scripts de empaquetado de escritorio
```

---

## Aplicación Móvil Oficial (iOS y Android)

Para proteger a los usuarios frente a clones fraudulentos en tiendas de aplicaciones, la **app móvil nativa oficial (`whoosh-mobile`) se mantiene en un repositorio privado separado y se distribuye exclusivamente en App Store y Google Play**, siendo totalmente interoperable con el protocolo abierto `whoosh-protocol`:

- **Alternativa Web 100% Open-Source**: Cualquier navegador móvil puede escanear el código QR y abrir `whoosh! Web` para transferir archivos P2P cifrados de extremo a extremo sin instalar nada.
- **Experiencia Móvil Nativa Oficial**: Añade envío rápido desde el menú Compartir de iOS, progreso en vivo en Dynamic Island (Live Activity), isla flotante en Android y transferencia LAN a máxima velocidad.

---

## Inicio Rápido

### 1. Ejecutar Pruebas de Rust
```bash
cargo test --workspace
```

### 2. Iniciar el Servidor de Señalización
```bash
cargo run -p whoosh-signaling
```
O desplegar con Docker:
```bash
docker compose up -d
```

### 3. Ejecutar el Portal Web (`apps/web`)
```bash
cd apps/web
npm install
npm run dev
```

### 4. Compilar la Interfaz de Escritorio (`apps/desktop`)
```bash
cd apps/desktop
npm install
npm run build
```

---

## Atajos de Teclado (Escritorio y macOS)

| Acción | macOS | Windows / Linux |
| :--- | :--- | :--- |
| Salir de la aplicación | `Cmd + Q` | `Alt + F4` |
| Cerrar ventana (ocultar a la barra de menús) | `Cmd + W` | — |
| Minimizar / Ocultar ventana | `Cmd + M` / `Cmd + H` | — |
| Copiar / Pegar / Cortar / Seleccionar todo / Deshacer | `Cmd + C / V / X / A / Z` | `Ctrl + C / V / X / A / Z` |
| Enviar archivos | `Cmd + O` | `Ctrl + O` |
| Emparejamiento QR y WebRTC | `Cmd + K` | `Ctrl + K` |
| Actualizar dispositivos e historial | `Cmd + R` | `Ctrl + R` |
| Abrir Ajustes | `Cmd + ,` | `Ctrl + ,` |
| Cambiar de pestaña (Inicio / QR / KVM / Directo) | `Cmd + 1 / 2 / 3 / 4` | `Ctrl + 1 / 2 / 3 / 4` |
| Cerrar modal / Volver al inicio | `Esc` | `Esc` |

---

## Licencia y Reserva de Marca y Recursos

- **Código Fuente**: Todo el código fuente de este repositorio está bajo la licencia **[Apache License 2.0](../../LICENSE)** (consulta [`deny.toml`](../../deny.toml) para dependencias permitidas).
- **Marcas y Recursos Visuales**: El nombre `whoosh!`, logotipos, iconos y recursos 3D/ilustraciones originales tienen **Todos los Derechos Reservados** según **[`LICENSE-ASSETS.md`](../../LICENSE-ASSETS.md)**. Las bifurcaciones bajo Apache-2.0 deben reemplazar las marcas y recursos protegidos por contenido propio.
