# Política de seguridad

## Versiones soportadas

Se da soporte a la rama `main` y a la última versión publicada del proyecto.

## Cómo reportar una vulnerabilidad

No publiques vulnerabilidades, claves API, secretos, archivos `state/live/secrets.json` ni logs privados en un issue público.

Usa el formulario privado de GitHub Security Advisories:

https://github.com/SergioXp/pulso/security/advisories/new

Incluye una descripción del problema, los pasos para reproducirlo y el impacto potencial. Si es posible, indica una versión o commit afectado.

## Manejo de secretos

- El modo papel no necesita claves API.
- Las claves live pueden guardarse en `state/live/secrets.json` con permisos `0600` o pasarse por variables de entorno. Esa carpeta está ignorada por git.
- Nunca subas `.env`, `state/`, `logs/`, `learning/` ni `dist/Pulso.app` a un repositorio.
- El dashboard escucha en `127.0.0.1` por defecto y no tiene autenticación. No lo expongas a redes no confiables.
- Si sospechas que una clave de Bitvavo se ha filtrado, revócala y crea una nueva de inmediato.

## Alcance

Pulso ejecuta órdenes reales solo si se activa el modo live con credenciales propias. Los stops y take profits los vigila el bot y no son órdenes nativas de Bitvavo. Los problemas de pérdidas de mercado no son vulnerabilidades de seguridad, pero puedes reportarlos como issue.
