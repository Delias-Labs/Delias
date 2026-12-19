//! BERT for the local embedder: candle-transformers' encoder behind an
//! embeddings layer of our own, which reads the vocabulary through `VocabTable`.
use candle_core::{DType, Result, Tensor};
use candle_nn::{Embedding, LayerNorm, Module, VarBuilder, embedding, layer_norm};
use candle_transformers::models::bert::{BertEncoder, Config};
use std::path::Path;

// https://github.com/huggingface/transformers/blob/6eedfa6dd15dc1e22a55ae036f681914e5a0d9a1/src/transformers/models/bert/modeling_bert.py#L180
struct BertEmbeddings {
    word_embeddings: VocabTable,
    position_embeddings: Embedding,
    token_type_embeddings: Embedding,
    layer_norm: LayerNorm,
}

impl BertEmbeddings {
    fn load(vb: VarBuilder, config: &Config, vocab: VocabTable) -> Result<Self> {
        let position_embeddings = embedding(
            config.max_position_embeddings,
            config.hidden_size,
            vb.pp("position_embeddings"),
        )?;
        let token_type_embeddings = embedding(
            config.type_vocab_size,
            config.hidden_size,
            vb.pp("token_type_embeddings"),
        )?;
        let layer_norm = layer_norm(
            config.hidden_size,
            config.layer_norm_eps,
            vb.pp("LayerNorm"),
        )?;
        Ok(Self {
            word_embeddings: vocab,
            position_embeddings,
            token_type_embeddings,
            layer_norm,
        })
    }

    fn forward(&self, input_ids: &Tensor, token_type_ids: &Tensor) -> Result<Tensor> {
        let (_bsize, seq_len) = input_ids.dims2()?;
        let input_embeddings = self
            .word_embeddings
            .gather(input_ids, self.token_type_embeddings.embeddings().dtype())?;
        let token_type_embeddings = self.token_type_embeddings.forward(token_type_ids)?;
        let position_ids = (0..seq_len as u32).collect::<Vec<_>>();
        let position_ids = Tensor::new(&position_ids[..], input_ids.device())?;
        let embeddings = (&input_embeddings + token_type_embeddings)?
            .broadcast_add(&self.position_embeddings.forward(&position_ids)?)?;
        self.layer_norm.forward(&embeddings)
    }
}

// https://github.com/huggingface/transformers/blob/6eedfa6dd15dc1e22a55ae036f681914e5a0d9a1/src/transformers/models/bert/modeling_bert.py#L874
pub struct BertModel {
    embeddings: BertEmbeddings,
    encoder: BertEncoder,
}

impl BertModel {
    /// Weights named `embeddings.*` / `encoder.*`, or under the model type
    /// (`bert.embeddings.*`) as some checkpoints have them.
    pub fn load(vb: VarBuilder, config: &Config, vocab: VocabTable) -> Result<Self> {
        let load = |vb: VarBuilder| -> Result<Self> {
            Ok(Self {
                embeddings: BertEmbeddings::load(vb.pp("embeddings"), config, vocab.clone())?,
                encoder: BertEncoder::load(vb.pp("encoder"), config)?,
            })
        };
        match (load(vb.clone()), &config.model_type) {
            (Err(err), Some(model_type)) => load(vb.pp(model_type)).map_err(|_| err),
            (loaded, _) => loaded,
        }
    }

    pub fn forward(
        &self,
        input_ids: &Tensor,
        token_type_ids: &Tensor,
        attention_mask: &Tensor,
    ) -> Result<Tensor> {
        let embedding_output = self.embeddings.forward(input_ids, token_type_ids)?;
        let dtype = embedding_output.dtype();
        // https://github.com/huggingface/transformers/blob/6eedfa6dd15dc1e22a55ae036f681914e5a0d9a1/src/transformers/models/bert/modeling_bert.py#L995
        let attention_mask = attention_mask.unsqueeze(1)?.unsqueeze(1)?.to_dtype(dtype)?;
        // torch.finfo(dtype).min
        let attention_mask = (attention_mask.ones_like()? - &attention_mask)?.broadcast_mul(
            &Tensor::try_from(f32::MIN)?
                .to_device(attention_mask.device())?
                .to_dtype(dtype)?,
        )?;
        self.encoder.forward(&embedding_output, &attention_mask)
    }
}

/// The vocabulary, read from the weights file a row at a time.
///
/// Why this exists: multilingual-e5-small's 250,000-word table is 384 MB in
/// f32 — most of the model, and nearly all of it never looked at. Loaded
/// the usual way it sat resident for as long as the model did. Here the file
/// is mapped and only the rows of the tokens in front of it are read, so what
/// stays resident is the encoder and the pages actually touched.
///
/// This is the whole reason the embeddings layer above is ours rather than
/// candle-transformers', whose encoder it feeds.
#[derive(Clone)]
pub struct VocabTable {
    map: std::sync::Arc<memmap2::Mmap>,
    offset: usize,
    rows: usize,
    dim: usize,
}

impl VocabTable {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let file = std::fs::File::open(path)?;
        // Safe: the file is ours, written whole and renamed into place, and
        // nothing rewrites it while the daemon runs.
        let map = unsafe { memmap2::Mmap::map(&file)? };
        let (header_len, metadata) = safetensors::SafeTensors::read_metadata(&map)?;
        let name = [
            "embeddings.word_embeddings.weight",
            "bert.embeddings.word_embeddings.weight",
        ]
        .into_iter()
        .find(|n| metadata.tensors().contains_key(*n))
        .ok_or_else(|| anyhow::anyhow!("no word embeddings in {}", path.display()))?;
        let info = &metadata.tensors()[name];
        anyhow::ensure!(
            info.dtype == safetensors::Dtype::F16,
            "the vocabulary is {:?}, expected f16 — was the model converted?",
            info.dtype
        );
        let [rows, dim] = info.shape[..] else {
            anyhow::bail!("word embeddings are not a matrix");
        };
        Ok(Self {
            map: std::sync::Arc::new(map),
            offset: 8 + header_len + info.data_offsets.0,
            rows,
            dim,
        })
    }

    /// (batch, seq) token ids → (batch, seq, dim) rows, in `dtype`.
    fn gather(&self, ids: &Tensor, dtype: DType) -> Result<Tensor> {
        let (b, s) = ids.dims2()?;
        let flat: Vec<u32> = ids.flatten_all()?.to_vec1()?;
        let mut out = Vec::with_capacity(flat.len() * self.dim);
        for &id in &flat {
            let id = id as usize;
            if id >= self.rows {
                candle_core::bail!("token id {id} outside a vocabulary of {}", self.rows);
            }
            let start = self.offset + id * self.dim * 2;
            let bytes = &self.map[start..start + self.dim * 2];
            out.extend(
                bytes
                    .chunks_exact(2)
                    .map(|c| half::f16::from_le_bytes([c[0], c[1]]).to_f32()),
            );
        }
        Tensor::from_vec(out, (b, s, self.dim), ids.device())?.to_dtype(dtype)
    }
}
