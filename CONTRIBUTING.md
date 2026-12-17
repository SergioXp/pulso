# Contribuir a Pulso

Gracias por querer mejorar Pulso. Antes de abrir un pull request, revisa estas reglas básicas.

## Antes de empezar

- No incluyas claves API, tokens, archivos `state/`, `logs/`, `learning/`, `.env`, capturas privadas ni datos personales.
- No subas la carpeta `dist/` ni `target/`; son artefactos generados.
- Mantén el modo papel como comportamiento por defecto.
- Para cambios grandes, abre primero un issue y describe el problema y el enfoque propuesto.

## Flujo de trabajo

1. Haz un fork del repositorio.
2. Crea una rama desde `main` con un nombre descriptivo.
3. Escribe cambios pequeños y enfocados.
4. Añade o actualiza pruebas cuando cambies lógica de negocio o de riesgo.
5. Ejecuta las comprobaciones antes de abrir el pull request.

## Comprobaciones obligatorias

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
node --check src/dashboard/assets/app.js
bash scripts/smoke-test.sh
```

El smoke test usa directorios temporales, puerto libre y la API pública de Bitvavo; no envía órdenes reales ni toca `state/` ni `logs/`.

## Código y documentación

- Sigue el estilo de Rust del proyecto y el formato de `cargo fmt`.
- Los mensajes visibles para el usuario y la documentación están en español.
- Actualiza el README o `docs/MODO_APRENDIZAJE.md` si cambias configuración, endpoints, archivos de estado o comportamiento.
- No inventes métricas ni resultados de trading. Si un cambio afecta a una prueba, indica qué se comprobó y qué no.

## Seguridad

No abras issues públicos con detalles de vulnerabilidades ni con secretos. Sigue [SECURITY.md](SECURITY.md).
