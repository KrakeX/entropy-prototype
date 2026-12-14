//! Cifrado de extremo a extremo del cliente.
//!
//! La criptografía vive en `entropy_protocol::e2e` (compartida con el nodo y con la
//! herramienta de medición). Aquí solo está la lógica del cliente que decide QUÉ
//! mensajes de intercambio de claves enviar ante cada evento del nodo.

pub mod e2e_client;
