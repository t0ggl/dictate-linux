use dictate_linux::asr::models::{final_model_spec, is_model_present, model_dir};
use dictate_linux::config::FinalModel;

#[test]
fn cohere_model_spec_downloads_all_parakeet_rs_artifacts() {
    let spec = final_model_spec(FinalModel::CohereTranscribeNano);
    assert_eq!(spec.id, "cohere-transcribe-2.0-nano");
    assert!(spec.repo_url.contains("cohere-transcribe-2.0-nano"));

    let names: Vec<&str> = spec.files.iter().map(|f| f.filename).collect();
    assert!(names.contains(&"encoder_model_quantized.onnx"));
    assert!(names.contains(&"encoder_model_quantized.onnx.data"));
    assert!(names.contains(&"decoder_model_merged_quantized.onnx"));
    assert!(names.contains(&"decoder_model_merged_quantized.onnx.data"));
    assert!(names.contains(&"tokenizer.json"));
    assert!(spec.files.iter().all(|f| f.url.contains(spec.id)));
}

#[test]
fn cohere_model_presence_requires_every_file() {
    let tmp = tempfile::tempdir().unwrap();
    let spec = final_model_spec(FinalModel::CohereTranscribeNano);
    let dir = model_dir(tmp.path(), spec);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(!is_model_present(tmp.path(), spec));

    for (i, file) in spec.files.iter().enumerate() {
        std::fs::write(dir.join(file.filename), b"stub").unwrap();
        assert_eq!(
            is_model_present(tmp.path(), spec),
            i + 1 == spec.files.len()
        );
    }
}
