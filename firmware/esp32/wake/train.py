#!/usr/bin/env python3
"""Train a microWakeWord model on the prepared features."""

import argparse
import hashlib
import json
import os
import random
import runpy
import sys
import time
from pathlib import Path

from metrics import operating_point

ROOT = Path(__file__).resolve().parents[3]
WAKE = ROOT / "target/wake"


def calibration_trim(frames, stride):
    if stride < 1 or frames < stride:
        raise ValueError("Calibration requires at least one full stride")
    return frames % stride


def build_config(run, negatives, duration_ms, steps, rates, batch_size):
    features = []
    for name, truth, weight, penalty, strategy in (
        ("positive", True, 2.0, 1.0, "truncate_start"),
        ("near_miss", False, 4.0, 3.0, "truncate_start"),
        ("mls", False, 5.0, 1.0, "random"),
        ("speech", False, 10.0, 1.0, "random"),
        ("dinner_party", False, 10.0, 1.0, "random"),
        ("no_speech", False, 5.0, 1.0, "random"),
        ("dinner_party_eval", False, 0.0, 1.0, "split"),
    ):
        base = run / "features" if name in {"positive", "near_miss", "mls"} else negatives
        features.append({"features_dir": str(base / name), "truth": truth,
                         "sampling_weight": weight, "penalty_weight": penalty,
                         "truncation_strategy": strategy, "type": "mmap"})
    return {"window_step_ms": 10, "clip_duration_ms": duration_ms,
            "train_dir": str(run / "trained_models/wakeword"), "features": features,
            "training_steps": steps, "learning_rates": rates, "batch_size": batch_size,
            "positive_class_weight": [1], "negative_class_weight": [20],
            "time_mask_max_size": [0], "time_mask_count": [0], "freq_mask_max_size": [0],
            "freq_mask_count": [0], "eval_step_interval": min(1000, sum(steps)),
            "target_minimization": 0.0, "minimization_metric": None,
            "maximization_metric": "recall_at_operating_point", "faph_limit": 0.5}


def validate_bounded(config, processor, model, test_set):
    """Evaluate fixed-cutoff activations on bounded, contiguous ambient segments."""
    import numpy as np

    data, truth, _ = processor.get_data(test_set, batch_size=config["batch_size"],
                                        features_length=config["spectrogram_length"],
                                        truncation_strategy="truncate_start")
    predictions = np.concatenate([np.asarray(model.predict_on_batch(data[i:i + 256])).ravel()
                                  for i in range(0, len(data), 256)])
    positive = truth.astype(bool)
    detected = predictions > 0.5
    tp = int(np.sum(detected & positive))
    fp = int(np.sum(detected & ~positive))
    tn = int(np.sum(~detected & ~positive))
    fn = int(np.sum(~detected & positive))
    recall = tp / max(1, tp + fn)
    clipped = np.clip(predictions, 1e-7, 1 - 1e-7)
    loss = float(-np.mean(truth * np.log(clipped) + (1 - truth) * np.log(1 - clipped)))
    auc_metric = __import__("tensorflow").keras.metrics.AUC()
    auc_metric.update_state(truth, predictions)
    metrics = {"accuracy": (tp + tn) / len(truth), "recall": recall,
               "precision": tp / max(1, tp + fp), "auc": float(auc_metric.result()),
               "loss": loss, "recall_at_no_faph": 0.0, "cutoff_for_no_faph": 1.0,
               "average_viable_recall": 0.0}
    started = time.monotonic()
    max_frames = int(config["ambient_seconds_per_provider"] * 100)
    window = config["spectrogram_length"]
    step = config["stride"]

    def scores_for(data):
        if np.issubdtype(data.dtype, np.uint16):
            data = data.astype(np.float32) * 0.0390625
        scores = []
        batch = []
        for end in range(window, len(data) + 1, step):
            batch.append(data[end - window:end])
            if len(batch) == 256:
                scores.extend(np.asarray(model.predict_on_batch(np.stack(batch))).ravel())
                batch.clear()
        if batch:
            scores.extend(np.asarray(model.predict_on_batch(np.stack(batch))).ravel())
        return scores

    ambient = []
    positives = []
    seconds = 0.0
    provider_seconds = []
    for provider in processor.feature_providers:
        if provider.label:
            for item in provider.feature_sets["validation"]:
                data = provider.loaded_features[item["loaded_feature_index"]][item["subindex"]]
                scores = scores_for(data)
                if scores:
                    positives.append(scores)
        if not provider.get_mode_size("validation_ambient"):
            continue
        remaining = max_frames
        used = 0.0
        for item in provider.feature_sets["validation_ambient"]:
            if remaining <= 0:
                break
            data = provider.loaded_features[item["loaded_feature_index"]][item["subindex"]]
            data = data[:remaining]
            if len(data) < window:
                continue
            remaining -= len(data)
            ambient.append(scores_for(data))
            used += len(data) * 0.01
        provider_seconds.append(used)
        seconds += used
    if not seconds or not positives:
        raise ValueError("Validation requires ambient audio and positive sequences")
    point = operating_point(ambient, seconds, positives, 5, config["faph_limit"])
    metrics.update({"ambient_false_positives": round(point["faph"] * seconds / 3600),
                    "ambient_false_positives_per_hour": point["faph"],
                    "recall_at_operating_point": point["recall"], "operating_point": point,
                    "provider_seconds": provider_seconds,
                    "validation_seconds": time.monotonic() - started})
    print(f"\nValidation: {seconds:.1f}s ambient, point {point}, "
          f"cost {metrics['validation_seconds']:.1f}s", flush=True)
    return metrics


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run", type=Path, required=True)
    parser.add_argument("--steps", default="1000", help="Comma-separated training phase lengths")
    parser.add_argument("--learning-rates", default="0.001", help="Rate for each phase")
    parser.add_argument("--batch-size", type=int, default=64)
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--ambient-seconds", type=int, default=1800,
                        help="Validation seconds per ambient source per checkpoint")
    parser.add_argument("--faph-limit", type=float, default=0.5)
    parser.add_argument("--resume", action="store_true", help="Resume weights and optimizer")
    parser.add_argument("--experiment", default="wakeword", help="Model directory name")
    parser.add_argument("--convert-only", action="store_true", help="Convert existing best weights")
    args = parser.parse_args()
    run = args.run.resolve()
    if not run.is_relative_to((WAKE / "run").resolve()):
        parser.error("--run must be inside target/wake/run")
    steps = [int(x) for x in args.steps.split(",")]
    rates = [float(x) for x in args.learning_rates.split(",")]
    if (not steps or len(steps) != len(rates) or min(steps) < 1 or min(rates) <= 0
            or args.batch_size < 1 or args.ambient_seconds < 1 or args.faph_limit < 0):
        parser.error("Invalid phase lengths, rates, batch size or ambient duration")
    if not args.experiment.isidentifier():
        parser.error("--experiment must be a simple identifier")
    model_dir = run / "trained_models" / args.experiment
    if model_dir.exists() and not (args.resume or args.convert_only):
        parser.error("Model output already exists; use --resume or a fresh run")
    if args.resume and not (model_dir / "restore").is_dir():
        parser.error("No checkpoint exists to resume")
    if args.convert_only:
        weights = model_dir / "best_weights.weights.h5"
        selection = model_dir / "selection.json"
        if not weights.is_file() or not selection.is_file():
            parser.error("No selected best weights exist to convert")
        metadata = json.loads(selection.read_text())
        digest = hashlib.sha256(weights.read_bytes()).hexdigest()
        if metadata.get("sha256") != digest:
            parser.error("Selected best weights have changed")
    clip = json.loads((run / "features/clip_info.json").read_text())
    config = build_config(run, WAKE / "data/negative", clip["model_clip_duration_ms"],
                          steps, rates, args.batch_size)
    config["train_dir"] = str(model_dir)
    config["ambient_seconds_per_provider"] = args.ambient_seconds
    config["faph_limit"] = args.faph_limit
    for item in config["features"]:
        if not Path(item["features_dir"]).is_dir():
            parser.error(f"Missing feature directory: {item['features_dir']}")
    run.mkdir(parents=True, exist_ok=True)
    import yaml
    config_path = run / f"training_parameters_{args.experiment}.yaml"
    config_path.write_text(yaml.safe_dump(config, sort_keys=False))
    os.environ["TF_FORCE_GPU_ALLOW_GROWTH"] = "true"
    os.environ.setdefault("TF_NUM_INTRAOP_THREADS", "2")
    os.environ.setdefault("TF_NUM_INTEROP_THREADS", "1")
    import importlib.util
    import numpy as np
    import tensorflow as tf
    import microwakeword.train as mww_train
    import microwakeword.test as mww_test
    import microwakeword.utils as mww_utils
    np.random.seed(args.seed)
    random.seed(args.seed)
    tf.random.set_seed(args.seed)
    for gpu in tf.config.list_physical_devices("GPU"):
        tf.config.experimental.set_memory_growth(gpu, True)
    if importlib.util.find_spec("tensorboard") is None:
        print("TensorBoard unavailable; scalar summaries disabled", flush=True)
        tf.summary.scalar = lambda *args, **kwargs: False
    observed_points = []
    original_train = mww_train.train

    def monitored_validation(config, processor, model, mode):
        result = validate_bounded(config, processor, model, mode)
        observed_points.append({**result["operating_point"],
                                "provider_seconds": result["provider_seconds"],
                                "validation_seconds": result["validation_seconds"]})
        return result

    def selected_train(model, config, processor):
        original_train(model, config, processor)
        point = max(observed_points, key=lambda p: p["recall"])
        weights = model_dir / "best_weights.weights.h5"
        metadata = {**point, "limit_per_hour": config["faph_limit"],
                    "observed": observed_points,
                    "sha256": hashlib.sha256(weights.read_bytes()).hexdigest()}
        (model_dir / "selection.json").write_text(json.dumps(metadata, indent=2) + "\n")
        if not point["qualified"]:
            print("WARNING: no cutoff met the false-activation limit; model is unqualified",
                  flush=True)

    mww_train.train = selected_train
    mww_train.validate_nonstreaming = monitored_validation
    original_convert = mww_utils.convert_saved_model_to_tflite

    def aligned_convert(config, audio_processor, **kwargs):
        class CalibrationData:
            def get_data(self, *args, **kwargs):
                values, labels, weights = audio_processor.get_data(*args, **kwargs)
                trim = calibration_trim(values.shape[1], config["stride"])
                return values[:, trim:, :], labels, weights
        return original_convert(config, CalibrationData(), **kwargs)

    mww_utils.convert_saved_model_to_tflite = aligned_convert
    # The upstream full ROC eagerly materializes hours of testing data. Evaluation is separate.
    def defer_full_roc(*args, **kwargs):
        print("Full ROC deferred to evaluate.py", flush=True)

    mww_test.tflite_streaming_model_roc = defer_full_roc
    sys.argv = ["microwakeword.model_train_eval", "--training_config", str(config_path),
                "--train", "0" if args.convert_only else "1", "--restore_checkpoint",
                "1" if args.resume else "0",
                "--test_tflite_streaming_quantized", "1", "--use_weights", "best_weights",
                "mixednet", "--pointwise_filters", "64,64,64,64", "--repeat_in_block",
                "1,1,1,1", "--mixconv_kernel_sizes", "[5], [7,11], [9,15], [23]",
                "--residual_connection", "0,0,0,0", "--first_conv_filters", "32",
                "--first_conv_kernel_size", "5", "--stride", "3"]
    started = time.monotonic()
    runpy.run_module("microwakeword.model_train_eval", run_name="__main__")
    print(f"Training and conversion seconds: {time.monotonic() - started:.2f}")


if __name__ == "__main__":
    main()
