//! Async TCP stream wrapper with optional `AES-128-CFB8` Minecraft encryption.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use rad_core::crypto::MinecraftCipher;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;

/// Wraps a [`TcpStream`] with an optional [`MinecraftCipher`] so `copy_bidirectional`
/// and framed packet I/O work seamlessly before and after encryption is enabled.
pub struct EncryptedStream {
    inner: TcpStream,
    cipher: Option<MinecraftCipher>,
    /// Encrypted bytes not yet accepted by the socket. Retained across
    /// partial writes/Pending so retries never re-copy or re-encrypt
    /// (the previous implementation restored a cloned cipher and
    /// re-encrypted the whole buffer on every retry).
    pending: Vec<u8>,
    pending_off: usize,
}

impl EncryptedStream {
    /// Creates a new unencrypted [`EncryptedStream`].
    #[must_use]
    pub fn new(inner: TcpStream) -> Self {
        Self {
            inner,
            cipher: None,
            pending: Vec::new(),
            pending_off: 0,
        }
    }

    /// Enables `AES-128-CFB8` encryption and decryption for all subsequent I/O.
    pub fn enable_encryption(&mut self, shared_secret: &[u8; 16]) {
        self.cipher = Some(MinecraftCipher::new(shared_secret));
    }

    /// Exports the current `AES-128-CFB8` cipher state, if encryption is enabled.
    #[must_use]
    pub fn cipher_state(&self) -> Option<rad_core::security::crypto::MinecraftCipherState> {
        self.cipher.as_ref().map(MinecraftCipher::snapshot)
    }

    /// Restores an [`EncryptedStream`] from a [`TcpStream`] and optional [`MinecraftCipherState`].
    #[allow(dead_code)]
    #[must_use]
    pub fn from_cipher_state(
        inner: TcpStream,
        state: Option<rad_core::security::crypto::MinecraftCipherState>,
    ) -> Self {
        Self {
            inner,
            cipher: state.map(MinecraftCipher::from_snapshot),
            pending: Vec::new(),
            pending_off: 0,
        }
    }

    /// Consumes the [`EncryptedStream`] and returns the underlying [`TcpStream`].
    #[must_use]
    pub fn into_inner(self) -> TcpStream {
        self.inner
    }

    /// Writes retained encrypted bytes from the pending buffer. The
    /// cipher has already advanced past all of them; partial writes and
    /// `Pending` simply keep the remainder for the next poll (the
    /// `AsyncWrite` contract guarantees the caller retries the same
    /// plaintext, whose encrypted form is exactly this buffer).
    fn poll_write_pending(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<usize>> {
        let remaining = &self.pending[self.pending_off..];
        match Pin::new(&mut self.inner).poll_write(cx, remaining) {
            Poll::Ready(Ok(n)) => {
                self.pending_off += n;
                if self.pending_off >= self.pending.len() {
                    self.pending.clear();
                    self.pending_off = 0;
                }
                Poll::Ready(Ok(n))
            }
            other => other,
        }
    }
}

impl AsyncRead for EncryptedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let poll = Pin::new(&mut self.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = &poll {
            let after = buf.filled().len();
            if after > before
                && let Some(cipher) = self.cipher.as_mut()
            {
                cipher.decrypt(&mut buf.filled_mut()[before..after]);
            }
        }
        poll
    }
}

impl AsyncWrite for EncryptedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        let Some(cipher) = this.cipher.as_mut() else {
            return Pin::new(&mut this.inner).poll_write(cx, buf);
        };
        if this.pending_off >= this.pending.len() {
            if buf.is_empty() {
                return Poll::Ready(Ok(0));
            }
            this.pending.clear();
            this.pending_off = 0;
            this.pending.extend_from_slice(buf);
            cipher.encrypt(&mut this.pending);
        }
        this.poll_write_pending(cx)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        let Some(cipher) = this.cipher.as_mut() else {
            return Pin::new(&mut this.inner).poll_write_vectored(cx, bufs);
        };
        // Retained encrypted bytes from an earlier partial write drain
        // first (1:1 plaintext<->ciphertext lengths for CFB8).
        if this.pending_off < this.pending.len() {
            return this.poll_write_pending(cx);
        }
        // Flatten once and encrypt in a single pass into the pending
        // buffer (previously only the first slice was written per call,
        // and every retry re-copied/re-encrypted the whole batch).
        let total: usize = bufs.iter().map(|b| b.len()).sum();
        if total == 0 {
            return Poll::Ready(Ok(0));
        }
        this.pending.clear();
        this.pending_off = 0;
        for buf in bufs {
            this.pending.extend_from_slice(buf);
        }
        cipher.encrypt(&mut this.pending);
        this.poll_write_pending(cx)
    }

    fn is_write_vectored(&self) -> bool {
        self.cipher.is_none() && self.inner.is_write_vectored()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn encrypted_vectored_write_sends_all_buffers() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut writer = EncryptedStream::new(tokio::net::TcpStream::connect(addr).await.unwrap());
        let (mut reader, _) = listener.accept().await.unwrap();
        writer.enable_encryption(&[7u8; 16]);
        let written = writer
            .write_vectored(&[
                io::IoSlice::new(b"hello "),
                io::IoSlice::new(b""),
                io::IoSlice::new(b"world"),
            ])
            .await
            .unwrap();
        assert_eq!(written, 11);
        writer.flush().await.unwrap();
        let mut raw = [0u8; 11];
        reader.read_exact(&mut raw).await.unwrap();
        let mut cipher = MinecraftCipher::new(&[7u8; 16]);
        cipher.decrypt(&mut raw);
        assert_eq!(&raw, b"hello world");
    }

    #[tokio::test]
    async fn encrypted_write_all_roundtrips() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut writer = EncryptedStream::new(tokio::net::TcpStream::connect(addr).await.unwrap());
        let (mut reader, _) = listener.accept().await.unwrap();
        writer.enable_encryption(&[9u8; 16]);
        writer.write_all(b"first-packet").await.unwrap();
        writer.write_all(b"second").await.unwrap();
        writer.flush().await.unwrap();
        let mut raw = [0u8; 18];
        reader.read_exact(&mut raw).await.unwrap();
        let mut cipher = MinecraftCipher::new(&[9u8; 16]);
        cipher.decrypt(&mut raw);
        assert_eq!(&raw, b"first-packetsecond");
    }
}
