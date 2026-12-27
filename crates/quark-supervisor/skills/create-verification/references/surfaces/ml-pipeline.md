# ML pipeline

**Launch and isolate.** Train or fine-tune on a small pinned sample, with a fixed seed, into a directory or experiment that only this run writes. The aim is to show that the pipeline works and nothing got clearly worse, not to make the model: say so in the driver, with the time and hardware one run takes. A step that needs a GPU the machine lacks is reported as not tried.

**Doctor.** The data has the expected checksum, the libraries are the locked versions, the device the run expects is there, and the output directory is empty.

**Drive.** The entry points people use: train, evaluate, export, then load the exported model fresh and ask it for predictions. Call the serving endpoint where there is one, with a good request, a malformed one and one too long.

**Evidence.** The metrics on a fixed evaluation set next to their thresholds and next to main's on the same set, the loss over the steps, a fixed list of inputs with the predictions before and after, the size of the model and the time an answer takes, and what changed in the model card.

**Traps.** Small samples are noisy: thresholds need room, and a result inside the noise is not an improvement. Evaluation data that got into training makes every number good; check the split. A seed does not make a GPU run repeat exactly, so compare with a tolerance.
