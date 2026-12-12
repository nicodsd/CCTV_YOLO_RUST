# Fase 0: resultados del spike (Rust + GPUI + OpenVINO)

Fecha: 11/12/2026. PC de desarrollo (no la netbook): 4 núcleos, Windows 10/11, GPU integrada disponible.
Video de prueba: `people-detection.mp4` (768x432, 12 fps), repetido para corridas largas.
Modelo: `yolo11n_int8_openvino_model` (el mismo que usa la app Python), entrada fija 1x3x320x320, salida 1x84x2100.

## Qué se probó

1. Cargar el modelo OpenVINO desde Rust, sin Python, con la librería `openvino_c.dll` que ya trae el paquete `openvino` del entorno.
2. Decodificar el video con `ffmpeg` por tubería (lo mismo servirá para RTSP).
3. Inferir, filtrar por confianza y hacer NMS en Rust.
4. Abrir una ventana GPUI y pintar el video con las cajas dibujadas encima.
5. Medir FPS, CPU y RAM.

## Comprobación de que la inferencia es la misma que la de Python

Se guardó una entrada aleatoria y se corrió en los dos lados:

| | Suma de la salida |
|---|---|
| Rust (API C de OpenVINO) | 1032698.5 |
| Python (openvino pip) | 1032698.5 |

Coincide al último decimal. La lectura del tensor, el preprocesado y la salida están bien.

Las detecciones por frame también coinciden con Python: con el frame estirado a 320x320 y confianza 0.25,
los dos encuentran casi nada en este video (máximo puntaje 0.21). No es un error del código: es el
modelo a 320 con la imagen deformada.

## Medición (misma máquina, mismo video, mismos 596 frames)

| | App Python actual (ultralytics) | Spike Rust CPU | Spike Rust GPU (iGPU) |
|---|---|---|---|
| FPS | 53.8 | **104.8** | 44.4 |
| ms por frame (promedio) | 18.0 | **9.5** | 22.4 |
| ms por frame (p95) | — | 12.8 | 23.7 |
| CPU | 224 % | 258 % | 91 % |
| RAM | 422 MB | **81 MB** | 265 MB |
| Carga del modelo | ~2 s | 0.9 s | 7.9 s |

Corrida larga en Rust: 3000 frames en 28.6 s, sin caídas ni subas de memoria.
La GPU integrada es más lenta que la CPU en esta máquina: el perfil por defecto debe ser CPU.

## Ventana GPUI

- Compila y abre en Windows (Win32 + DirectX 11). Primera compilación del binario del visor: 52 s.
- Muestra el video y la caja de estado. Medido: ventana 976x639, RAM estable entre 133 y 135 MB
  durante 35 s, CPU ~240 % (igual que el benchmark: la ventana no agrega costo relevante).
- No se vio la ventana durante más de 35 s, así que no está probado que no pierda memoria en una sesión larga.

## Matriz para los perfiles (ritmo real de la cámara)

Una aclaración importante: sin límite de ritmo el programa procesa más rápido que el video, y entonces
"1 de cada N" no muestra ahorro de CPU (el programa simplemente procesa más video). Por eso la matriz
se corre con `--pace`, que obliga a respetar el ritmo de la cámara. Ese es el número que sirve para
elegir perfiles.

Esta PC (i3-9100F, 4 núcleos, video de 12 fps). Limitar a 12 fps:

| imgsz | 1 de N | FPS video | ms por inferencia | CPU | RAM | objetos/frame |
|---|---|---|---|---|---|---|
| 320 | 1 | 12.0 | 8.3 | 31 % | 82 MB | 0.49 |
| 320 | 2 | 12.0 | 8.2 | 17 % | 82 MB | 0.50 |
| 320 | 3 | 12.0 | 8.6 | 1 % | 81 MB | 0.46 |
| 480 | 1 | 12.0 | 16.2 | 52 % | 85 MB | 0.60 |
| 480 | 2 | 12.0 | 19.6 | 30 % | 86 MB | 0.60 |
| 480 | 3 | 12.0 | 25.1 | 32 % | 85 MB | 0.61 |

La misma matriz limitada a 25 fps:

| imgsz | 1 de N | FPS video | ms por inferencia | CPU | RAM | objetos/frame |
|---|---|---|---|---|---|---|
| 320 | 1 | 25.0 | 12.4 | 74 % | 81 MB | 0.49 |
| 320 | 2 | 25.0 | 12.3 | 37 % | 81 MB | 0.50 |
| 320 | 3 | 25.0 | 12.5 | 28 % | 82 MB | 0.46 |
| 480 | 1 | 25.0 | 24.9 | 142 % | 85 MB | 0.60 |
| 480 | 2 | 25.0 | 24.7 | 73 % | 86 MB | 0.60 |
| 480 | 3 | 25.0 | 24.5 | 50 % | 86 MB | 0.61 |

Dato de detección: a 480 el modelo encuentra algo más que a 320 (0.60 contra 0.49 objetos por frame).

## Cómo obtener los números de la netbook

Esta PC no es la netbook, así que estos números no alcanzan para fijar los perfiles. Quedó armado un
paquete listo para correr allá: `netbook_pack/`. Se copia a la netbook y se ejecuta un comando
(ver `netbook_pack/INSTRUCCIONES.txt`). Tarda unos 4 minutos y devuelve un `.csv` con la misma matriz.
El paquete incluye los dos modelos, el video de prueba y el programa ya compilado; no hay que instalar
nada, solo necesita la carpeta `openvino\libs` del entorno de la app.

### Regla para elegir (a confirmar con el CSV)

- Liviano: que deje la netbook usable, CPU por debajo del 60 % con la cámara andando.
- Medio: el mejor equilibrio entre detección y CPU.
- Exigente: lo máximo que la máquina aguante sin trabarse.

Si la netbook rinde la mitad que esta PC, quedaría: liviano 320 con 1 de cada 3, medio 320 con 1 de
cada 2, exigente 480 con 1 de cada 2. Es una estimación, no una medición: hay que confirmarla con el
CSV de la netbook.

## Paquete para Windows (para probar a mano)

El visor ya se puede compilar, empaquetar y repartir: `./package.sh` deja en `dist/`
`CCTVVision/` y dos zips (`...-win64.zip` 98 MB completo, `...-win64-sin-ffmpeg.zip` 32 MB).
Quien lo recibe descomprime y hace doble clic; el programa abre un dialogo para elegir el video,
lo repite solo a velocidad real y dibuja las cajas. No pide instalar Python, OpenVINO,
ffmpeg ni Visual C++ (la libreria de C va dentro del .exe).

Prueba hecha acá: se descomprimió el zip en la carpeta temporal y se abrió el programa.
Ventana de 976x639, 130 a 141 MB de memoria estable, 12.0 FPS (el ritmo del video) y 8 ms
por inferencia. Las dos variantes (con y sin ffmpeg) abrieron y reprodujeron el video.
No se probó en otra computadora.

## Problemas encontrados (importante para la app final)

1. **Entrada fija de 320x320.** El modelo no acepta otro tamaño. Cada perfil (liviano/medio/exigente)
   necesita su propio modelo exportado, o un modelo con tamaño dinámico.
2. **Hay que usar el mismo encuadre que ultralytics (letterbox).** Estirar la imagen a 320x320 hace
   que el modelo casi no detecte. En la app final la imagen se escala manteniendo proporción y se
   rellena con gris, y luego las cajas se llevan de vuelta al tamaño original.
3. **ffmpeg es un programa aparte.** El spike lo llama como proceso externo. Para la app hay que
   decidir: incluir un ffmpeg reducido (unos 30-100 MB) o usar una librería de video de Rust.
4. **`ov_tensor_data` devuelve un código y escribe el puntero en un parámetro.** No devuelve el puntero
   como en versiones viejas. Está resuelto en `src/ov.rs`.
5. Las medidas son de esta PC, no de la netbook. Hay que repetir el benchmark en la netbook antes de
   fijar los perfiles.

## Veredicto

El camino es viable: Rust habla con OpenVINO sin Python, es casi 2 veces más rápido, usa 5 veces menos
RAM, y GPUI abre una ventana y pinta video en esta máquina. Los puntos 1 a 3 son trabajo de diseño de
la app, no bloqueos del stack.

Siguiente paso sugerido: repetir esta misma medición en la netbook con 1 de cada N frames y con el
modelo a 480, y recién después armar la app con consola, perfiles y logs.
