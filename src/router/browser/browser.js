export function canSwitch() {
    return typeof globalThis.AudioContext?.prototype.setSinkId === "function" ||
        typeof globalThis.HTMLMediaElement?.prototype.setSinkId === "function"
}

export function canPrompt() {
    return canSwitch() && typeof navigator.mediaDevices?.selectAudioOutput === "function"
}

export async function outputs() {
    if (!canSwitch() || !navigator.mediaDevices?.enumerateDevices) return []
    const devices = await navigator.mediaDevices.enumerateDevices()
    return devices.filter(d => d.kind === "audiooutput" && d.deviceId && d.deviceId !== "default")
}

export async function promptOutput() {
    if (!canPrompt()) throw new Error("Audio output picker unavailable")
    return navigator.mediaDevices.selectAudioOutput()
}

export async function channelLimit(id, sampleRate) {
    const sink = new Sink(sampleRate)
    try {
        return await sink.select(id)
    } finally {
        sink.close()
    }
}

export class Sink {
    constructor(sampleRate) {
        this.context = new AudioContext({ sampleRate })
    }

    async select(id) {
        const context = this.context
        const destination = context.destination
        this.output = destination
        if (id && !context.setSinkId) {
            if (!canSwitch()) return 0
            this.player = new Audio()
            await this.player.setSinkId(id)
            this.output = context.createMediaStreamDestination()
            this.player.srcObject = this.output.stream
            return 2
        }
        if (id) await context.setSinkId(id)
        return Math.min(32, destination.maxChannelCount)
    }

    async prepare(id, channels, processor) {
        const context = this.context
        const maximum = await this.select(id)
        if (channels > maximum) return 0
        this.output.channelCount = channels
        this.output.channelInterpretation = "discrete"
        const url = URL.createObjectURL(new Blob([processor], { type: "text/javascript" }))
        try {
            await context.audioWorklet.addModule(url)
        } finally {
            URL.revokeObjectURL(url)
        }
        if (context.state === "closed") throw new Error("Output closed")
        this.node = new AudioWorkletNode(context, "samplerlib", {
            numberOfInputs: 0,
            outputChannelCount: [channels],
            channelInterpretation: "discrete",
        })
        await Promise.all([context.resume(), this.player?.play()])
        return maximum
    }

    connect(render, report) {
        const port = this.node.port
        const refill = () => {
            const block = render()
            port.postMessage(block, [block.buffer])
        }
        port.onmessage = ({ data }) => {
            if (data === "refill") refill()
            else report(false)
        }
        const lost = () => {
            this.close()
            report(true)
        }
        this.node.onprocessorerror = lost
        if (this.player) this.player.onerror = lost
        this.context.onstatechange = () => {
            if (this.context.state === "closed") lost()
        }
        refill()
        refill()
        refill()
        this.node.connect(this.output)
    }

    close() {
        if (this.closed) return
        this.closed = true
        if (this.node) {
            this.node.onprocessorerror = null
            this.node.port.onmessage = null
            this.node.port.close()
            this.node.disconnect()
        }
        if (this.player) {
            this.player.onerror = null
            this.player.pause()
            this.player.srcObject = null
        }
        this.context.onstatechange = null
        if (this.context.state !== "closed") this.context.close()
    }
}
