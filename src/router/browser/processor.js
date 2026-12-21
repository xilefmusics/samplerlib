class RouterProcessor extends AudioWorkletProcessor {
    constructor() {
        super()
        this.queue = []
        this.offset = 0
        this.empty = true
        this.port.onmessage = ({ data }) => this.queue.push(data)
    }

    process(_, [output]) {
        for (let frame = 0; frame < output[0].length; frame++) {
            const block = this.queue[0]
            if (!block) {
                if (!this.empty) this.port.postMessage("underrun")
                this.empty = true
                break
            }
            this.empty = false
            for (let channel = 0; channel < output.length; channel++) {
                output[channel][frame] = block[this.offset++]
            }
            if (this.offset === block.length) {
                this.queue.shift()
                this.offset = 0
                this.port.postMessage("refill")
            }
        }
        return true
    }
}

registerProcessor("samplerlib", RouterProcessor)
